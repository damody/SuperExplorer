#Requires -Version 7.0
param(
    [Parameter(Mandatory)][int]$TargetProcessId,
    [Parameter(Mandatory)][int]$OtherProcessId,
    [Parameter(Mandatory)][string]$FileName,
    [switch]$RequireSelection,
    [switch]$BackgroundTab
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'UitestHeadful.psm1') -Force
Initialize-UitestHeadful

function Get-Window([int]$ProcessId) {
    $process = Get-Process -Id $ProcessId
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    try {
        do {
            $process.Refresh()
            if ($process.HasExited) { throw "Window process $ProcessId exited during verification." }
            if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
                return [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
            }
            Start-Sleep -Milliseconds 100
        } while ([DateTime]::UtcNow -lt $deadline)
        throw "Window process $ProcessId did not publish a window."
    } finally {
        $process.Dispose()
    }
}

function Test-RowSelected($Row) {
    $pattern = $null
    if (!$Row.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) {
        throw "File row '$($Row.Current.Name)' did not expose SelectionItemPattern."
    }
    ([Windows.Automation.SelectionItemPattern]$pattern).Current.IsSelected
}

function Find-FileRow($Root, [string]$Name) {
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty,
        [Windows.Automation.ControlType]::ListItem
    )
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        foreach ($row in $Root.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
            try {
                $label = $row.Current.Name
                if ($label -eq $Name -or $label.StartsWith("$Name ")) { return $row }
            } catch [Windows.Automation.ElementNotAvailableException] { }
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "File row '$Name' was missing from window $($Root.Current.NativeWindowHandle)."
}

$target = Get-Window $TargetProcessId
$other = Get-Window $OtherProcessId
$targetMarkerName = if ($BackgroundTab -and !$RequireSelection) { 'active-window.txt' } else { 'target-window.txt' }
$targetMarker = Find-FileRow $target $targetMarkerName
$otherMarker = Find-FileRow $other 'other-window.txt'
$otherRow = Find-FileRow $other $FileName
$targetSelection = 0

if ($RequireSelection) {
    $targetRow = Find-FileRow $target $FileName
    $deadline = [DateTime]::UtcNow.AddSeconds(6)
    while (!(Test-RowSelected $targetRow)) {
        if ([DateTime]::UtcNow -ge $deadline) { throw 'The download appeared in the target window without being selected.' }
        Start-Sleep -Milliseconds 100
        $targetRow = Find-FileRow $target $FileName
    }
    $targetSelection += 1
}

$targetSelection += [int](Test-RowSelected $targetMarker)
$otherSelection = [int](Test-RowSelected $otherMarker) + [int](Test-RowSelected $otherRow)
$expected = if ($RequireSelection) { 1 } else { 0 }
if ($targetSelection -ne $expected -or $otherSelection -ne 0) {
    throw "Unexpected selection counts. Target $targetSelection, other $otherSelection, expected target $expected."
}

$tabCondition = [Windows.Automation.PropertyCondition]::new(
    [Windows.Automation.AutomationElement]::ControlTypeProperty,
    [Windows.Automation.ControlType]::TabItem
)
$targetTabCount = $target.FindAll([Windows.Automation.TreeScope]::Descendants, $tabCondition).Count
if ($BackgroundTab -and $targetTabCount -ne 2) {
    throw "The target window has $targetTabCount tabs. Expected the two original tabs."
}

[ordered]@{
    targetWindow = $target.Current.NativeWindowHandle
    targetProcess = $TargetProcessId
    targetSelected = $targetSelection
    targetTabCount = $targetTabCount
    otherWindow = $other.Current.NativeWindowHandle
    otherProcess = $OtherProcessId
    otherSelected = $otherSelection
} | ConvertTo-Json
