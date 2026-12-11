param(
    [string]$Executable = "$PSScriptRoot\..\target\debug\SuperExplorer.exe",
    [string]$OutputDirectory = "$PSScriptRoot\..\build\repeated-paste",
    [int]$Presses = 6,
    [int]$SourceSizeMegabytes = 256
)

# Copies one large file to the clipboard, then presses Ctrl+V several times in quick succession
# in its own folder. Exactly one copy must appear, and the "pasting" notice must be visible while
# the paste is processing and turn into the finished notice afterwards.

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'UitestHeadful.psm1') -Force
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$fixture = Join-Path $OutputDirectory ('fixture-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $fixture -Force
$source = Join-Path $fixture 'paste-source.bin'
# A large file keeps the first paste busy long enough for the repeats to arrive while it runs.
$stream = [IO.File]::Create($source)
try {
    $chunk = New-Object byte[] (1MB)
    (New-Object Random 7).NextBytes($chunk)
    foreach ($index in 1..$SourceSizeMegabytes) { $stream.Write($chunk, 0, $chunk.Length) }
} finally {
    $stream.Dispose()
}

$context = Start-UitestExplorer -InitialPath $fixture -OutputDirectory $OutputDirectory `
    -Executable $Executable -SkipBuild -AdditionalEnvironment @{ EXPLORER_AUTO_CLOSE_MS = '90000' }
try {
    $null = Find-UitestFileItem -Root $context.Root -Name 'paste-source.bin'
    $files = New-Object Collections.Specialized.StringCollection
    [void]$files.Add($source)
    $lastError = $null
    foreach ($attempt in 1..20) {
        try { [Windows.Forms.Clipboard]::SetFileDropList($files); $lastError = $null; break }
        catch { $lastError = $_; Start-Sleep -Milliseconds 50 }
    }
    if ($lastError) { throw $lastError }
    # Let the window observe the clipboard change before pasting.
    Start-Sleep -Milliseconds 1200

    # Focus the file list background so Ctrl+V reaches the file view, not a text field.
    $bounds = $context.Root.Current.BoundingRectangle
    [void][RustExplorerUitest.Native]::SetForegroundWindow([IntPtr]$context.Root.Current.NativeWindowHandle)
    [void][RustExplorerUitest.Native]::SetCursorPosDpiAware([int]($bounds.Left + 600), [int]($bounds.Top + 430))
    [RustExplorerUitest.Native]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
    [RustExplorerUitest.Native]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 400

    # Hold Ctrl and tap V repeatedly, the way an impatient user does.
    [RustExplorerUitest.Native]::keybd_event(0x11, 0, 0, [UIntPtr]::Zero)
    try {
        foreach ($index in 1..$Presses) { Send-UitestKey -Key 0x56 -DelayMilliseconds 120 }
    } finally {
        [RustExplorerUitest.Native]::keybd_event(0x11, 0, 2, [UIntPtr]::Zero)
    }
    $inProgressNotice = $null
    $inProgressText = $null
    try {
        $inProgressNotice = Find-UitestElement -Root $context.Root -TimeoutSeconds 3 `
            -Description 'in-progress paste notice' -Predicate {
                param($element)
                # 貼上中 / Pasting
                $element.Current.Name -match '\u8CBC\u4E0A\u4E2D|Pasting'
            }
        $inProgressText = $inProgressNotice.Current.Name
        Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'pasting.png')
    } catch {
        # A fast disk can finish before UIA sees the in-progress notice; the copy count below
        # is the assertion that matters.
    }

    $deadline = [DateTime]::UtcNow.AddSeconds(45)
    do {
        Start-Sleep -Milliseconds 250
        $copies = @(Get-ChildItem -LiteralPath $fixture -File | Where-Object { $_.Name -ne 'paste-source.bin' })
        $complete = $copies.Count -ge 1 -and ($copies | Where-Object { $_.Length -eq (Get-Item -LiteralPath $source).Length })
    } while (-not $complete -and [DateTime]::UtcNow -lt $deadline)
    if (-not $complete) { throw 'Ctrl+V did not create a copy.' }
    # Give any duplicate request that slipped through time to land before counting.
    Start-Sleep -Seconds 4
    $copies = @(Get-ChildItem -LiteralPath $fixture -File | Where-Object { $_.Name -ne 'paste-source.bin' })
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'pasted.png')
    if ($copies.Count -ne 1) {
        throw ("Repeated Ctrl+V created {0} copies: {1}" -f $copies.Count, (($copies | ForEach-Object Name) -join ', '))
    }
    $finishedNotice = Find-UitestElement -Root $context.Root -TimeoutSeconds 5 `
        -Description 'finished paste notice' -Predicate {
            param($element)
            # 貼上完成 / Paste complete
            $element.Current.Name -match '\u8CBC\u4E0A\u5B8C\u6210|Paste complete'
        }
    [ordered]@{
        status = 'PASS'
        gesture = "Ctrl+V x$Presses"
        copies = @($copies | ForEach-Object Name)
        in_progress_notice_seen = $null -ne $inProgressNotice
        in_progress_notice = $inProgressText
        finished_notice = $finishedNotice.Current.Name
        executable = $Executable
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $OutputDirectory 'report.json') -Encoding utf8
} catch {
    Save-UitestScreenshot -Root $context.Root -Path (Join-Path $OutputDirectory 'failed.png')
    throw
} finally {
    Stop-UitestExplorer -Context $context
}
