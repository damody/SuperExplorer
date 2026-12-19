param(
    [Parameter(Mandatory)][string]$Phase,
    [Parameter(Mandatory)][string]$OutputPath,
    [ValidateRange(1, 600)][int]$SampleCount = 3,
    [ValidateRange(1, 600)][int]$IntervalSeconds = 2
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-MftDiagnostics([byte]$Kind) {
    $pipe = [IO.Pipes.NamedPipeClientStream]::new(
        '.', 'SuperExplorerMftFolderSizeV1',
        [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::Asynchronous
    )
    $timeout = [Threading.CancellationTokenSource]::new(3000)
    try {
        $pipe.Connect(1000)
        $request = [byte[]]::new(24)
        [BitConverter]::GetBytes([uint32]0x51464D53).CopyTo($request, 0)
        $request[4] = 1
        $request[18] = $Kind
        $pipe.Write($request, 0, $request.Length)

        $response = [byte[]]::new(64)
        $offset = 0
        while ($offset -lt $response.Length) {
            $read = $pipe.ReadAsync(
                $response, $offset, $response.Length - $offset, $timeout.Token
            ).GetAwaiter().GetResult()
            if ($read -eq 0) { throw 'MFT service closed the diagnostics stream early.' }
            $offset += $read
        }
        if ([BitConverter]::ToUInt32($response, 0) -ne 0x51464D53 -or
            [BitConverter]::ToUInt16($response, 4) -ne 1 -or
            [BitConverter]::ToUInt16($response, 6) -ne 0) {
            throw 'Unexpected MFT diagnostics response.'
        }
        return ,$response
    } finally {
        $timeout.Dispose()
        $pipe.Dispose()
    }
}

$root = Split-Path $PSScriptRoot -Parent
$revision = git -C $root rev-parse HEAD
if ($LASTEXITCODE -ne 0) { throw 'Could not resolve the workspace revision.' }
$output = [IO.Path]::GetFullPath($OutputPath)
$null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output))
$samples = @(for ($sample = 0; $sample -lt $SampleCount; $sample++) {
    $diag = $null
    $diagnosticsError = $null
    try {
        $totals = Read-MftDiagnostics 1
        $breakdown = Read-MftDiagnostics 2
        $diag = [ordered]@{
            volume_index_estimated_bytes = [BitConverter]::ToUInt64($breakdown, 8)
            file_names_estimated_bytes = [BitConverter]::ToUInt64($breakdown, 16)
            aggregates_estimated_bytes = [BitConverter]::ToUInt64($breakdown, 24)
            result_lru_estimated_bytes = [BitConverter]::ToUInt64($totals, 16)
            persisted_index_bytes = [BitConverter]::ToUInt64($totals, 40)
        }
    } catch {
        $diagnosticsError = $_.Exception.Message
    }
    $processes = @(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter (
        "Name LIKE 'SuperExplorer%' OR Name LIKE 'Everything#%' OR Name = 'Everything' " +
        "OR Name LIKE 'explorer-extension-%'"
    ) | Where-Object { $_.IDProcess -gt 0 } | Sort-Object IDProcess | ForEach-Object {
        [ordered]@{
            name = $_.Name
            pid = $_.IDProcess
            working_set_bytes = $_.WorkingSet
            private_working_set_bytes = $_.WorkingSetPrivate
            private_bytes = $_.PrivateBytes
            peak_working_set_bytes = $_.WorkingSetPeak
        }
    })
    [ordered]@{
        sampled_at = [DateTimeOffset]::UtcNow.ToString('o')
        processes = $processes
        mft = $diag
        diagnostics_error = $diagnosticsError
    }
    if ($sample + 1 -lt $SampleCount) { Start-Sleep -Seconds $IntervalSeconds }
})

[ordered]@{
    phase = $Phase
    workspace_revision = $revision
    samples = $samples
} | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $output -Encoding utf8
Get-Item -LiteralPath $output
