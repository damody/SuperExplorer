param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [string]$Executable = '',
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'UitestHeadful.psm1') -Force

$output = [IO.Path]::GetFullPath($OutputDirectory)
$folder = Join-Path $output '下載 測試'
$target = Join-Path $folder '報告 å.txt'
$null = New-Item -ItemType Directory -Path $folder -Force
Set-Content -LiteralPath $target -Value 'Target fixture'
Set-Content -LiteralPath (Join-Path $folder '同資料夾.txt') -Value 'Control fixture'
$context = $null
try {
    $params = @{
        InitialPath = ''
        OutputDirectory = $output
        Executable = $Executable
        SkipBuild = $SkipBuild
        Arguments = @("/select,$target")
        AdditionalEnvironment = @{ EXPLORER_AUTO_CLOSE_MS = '90000' }
    }
    $context = Start-UitestExplorer @params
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
        scenario = 'cold /select launch'
        target = $target
        selected_count = $selected
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'report.json') -Encoding utf8
} finally {
    if ($null -ne $context) { Stop-UitestExplorer -Context $context }
}
