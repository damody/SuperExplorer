param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [string]$Executable = '',
    [switch]$SkipBuild,
    [switch]$Warm,
    [switch]$SplitSelect
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'UitestHeadful.psm1') -Force

$output = [IO.Path]::GetFullPath($OutputDirectory)
$folder = Join-Path $output '下載 測試'
$target = Join-Path $folder '報告 å.txt'
$revealArguments = if ($SplitSelect) { @('/select,', $target) } else { @("/select,$target") }
$null = New-Item -ItemType Directory -Path $folder -Force
Set-Content -LiteralPath $target -Value 'Target fixture'
Set-Content -LiteralPath (Join-Path $folder '同資料夾.txt') -Value 'Control fixture'
$context = $null
$sessionMarker = $null
$secondary = $null
try {
    $params = @{
        InitialPath = ''
        OutputDirectory = $output
        Executable = $Executable
        SkipBuild = $SkipBuild
        AdditionalEnvironment = @{ EXPLORER_AUTO_CLOSE_MS = '90000' }
    }
    if ($Warm) {
        $params.Executable = if ($Executable) { [IO.Path]::GetFullPath($Executable) } else {
            Join-Path $PSScriptRoot '..\target\debug\SuperExplorer.exe'
        }
        $params.Executable = [IO.Path]::GetFullPath($params.Executable)
        $peers = @(Get-Process -Name SuperExplorer -ErrorAction SilentlyContinue |
            Where-Object Path -eq $params.Executable)
        if ($peers.Count -ne 0) {
            throw "The test executable already has a running instance: $($params.Executable)"
        }
        $params.InitialPath = Join-Path $output 'start'
        $null = New-Item -ItemType Directory -Path $params.InitialPath -Force
        Set-Content -LiteralPath (Join-Path $params.InitialPath 'initial.txt') -Value 'Initial tab'
        # The isolated primary skips the ordinary launch marker and shell hooks.
        $sessionMarker = [Threading.Mutex]::new($false, 'Local\SuperExplorer.LaunchSession.v1')
    } else {
        $params.Arguments = @($revealArguments)
    }
    $context = Start-UitestExplorer @params
    if ($Warm) {
        $null = Find-UitestFileItem -Root $context.Root -Name 'initial.txt'
        $request = [Diagnostics.ProcessStartInfo]::new($params.Executable)
        $request.UseShellExecute = $false
        $request.CreateNoWindow = $true
        $request.Environment['LOCALAPPDATA'] = Join-Path $output 'localappdata'
        $request.Environment['EXPLORER_LOG_DIR'] = Join-Path $output 'secondary-log'
        foreach ($name in 'EXPLORER_AUTO_CLOSE_MS', 'EXPLORER_VISUAL_FIXTURE', 'SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION') {
            [void]$request.Environment.Remove($name)
        }
        foreach ($argument in $revealArguments) { [void]$request.ArgumentList.Add($argument) }
        $secondary = [Diagnostics.Process]::Start($request)
        if (-not $secondary.WaitForExit(6000) -or $secondary.ExitCode -ne 0) {
            throw 'The warm selection invocation did not exit successfully.'
        }
        $secondaryLog = Join-Path $request.Environment['EXPLORER_LOG_DIR'] 'explorer.log'
        if (-not (Select-String -LiteralPath $secondaryLog -SimpleMatch 'event="startup_forwarded_intercepted_tab"' -Quiet)) {
            throw 'The secondary invocation did not report forwarding the request.'
        }
    }
    $leaf = Split-Path -Leaf $target
    $row = Find-UitestFileItem -Root $context.Root -Name $leaf
    $pattern = $null
    if (-not $row.TryGetCurrentPattern(
        [Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern
    ) -or -not ([Windows.Automation.SelectionItemPattern]$pattern).Current.IsSelected) {
        throw "file item is visible but not selected: $($row.Current.Name)"
    }
    $selected = Get-UitestSelectedCount -Root $context.Root
    if ($selected -ne 1) { throw "expected one selected item, found $selected" }
    [ordered]@{
        scenario = if ($Warm) { 'warm /select launch' } else { 'cold /select launch' }
        split_select = [bool]$SplitSelect
        target = $target
        selected_count = $selected
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'report.json') -Encoding utf8
} finally {
    if ($null -ne $secondary) {
        $secondary.Refresh()
        Stop-UitestExplorer -Context @{ Process = $secondary; Hwnd = $secondary.MainWindowHandle }
    }
    if ($null -ne $context) { Stop-UitestExplorer -Context $context }
    if ($null -ne $sessionMarker) { $sessionMarker.Dispose() }
}
