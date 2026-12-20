#Requires -Version 7.0
param(
    [string]$MakeNsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
    [string]$OutputDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if (!$OutputDirectory) {
    $OutputDirectory = Join-Path $root "target/installer-selection-$([Guid]::NewGuid().ToString('N'))"
}
$work = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$configuration = Get-Content -LiteralPath (Join-Path $root 'installer/SuperExplorer.nsi') -Raw
$shared = Get-Content -LiteralPath (Join-Path $root 'installer/SuperDesktopFiles.nsh') -Raw

function Read-SourceBlock([string]$Source, [string]$Start, [string]$End) {
    $pattern = '(?ms)^' + [regex]::Escape($Start) + '\b.*?^' + [regex]::Escape($End) + '\b'
    $block = [regex]::Match($Source, $pattern)
    if (!$block.Success) { throw "Cannot find $Start" }
    $block.Value
}

# Exercise production selection with environment fixtures in place of registry reads.
$normalize = Read-SourceBlock $shared '!macro NormalizeSuperDesktopDirectory' '!macroend'
$owner = Read-SourceBlock $shared '!macro ReadSuperDesktopOwner' '!macroend'
$owner = $owner.Replace('ReadRegStr ${DIRECTORY} HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallDir"',
    'ReadEnvStr ${DIRECTORY} "SUPERDESKTOP_FIXTURE_REGISTERED"')
$owner = $owner.Replace('ReadRegStr ${OWNER} HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallOwner"',
    'ReadEnvStr ${OWNER} "SUPERDESKTOP_FIXTURE_OWNER"')
$owner = $owner.Replace('ReadRegStr ${OWNER} HKLM "Software\SuperExplorer" "InstallDir"',
    'ReadEnvStr ${OWNER} "SUPERDESKTOP_FIXTURE_EXPLORER"')
if ($owner -match 'ReadRegStr') { throw 'The isolated fixture has an unexpected registry read.' }

$fixtureScript = Join-Path $work 'selection.nsi'
$fixtureExe = Join-Path $work 'selection.exe'
$identityFixture = Join-Path $work 'identity-fixture.ps1'
@'
param([switch]$Unregister, [string]$InstallDirectory)
$ErrorActionPreference = 'Stop'
if (!$Unregister -or !(Test-Path -LiteralPath (Join-Path $InstallDirectory 'desktop.txt'))) {
    throw 'Unregistration did not target the installed desktop fixture.'
}
if ($env:SUPERDESKTOP_FIXTURE_UNREGISTER_FAIL -eq 'yes') { throw 'Injected notification removal failure.' }
'package removed' | Set-Content -LiteralPath (Join-Path $InstallDirectory 'identity-removed.txt')
'@ | Set-Content -LiteralPath $identityFixture -Encoding utf8BOM
$unregister = Read-SourceBlock $shared '!macro UnregisterSuperDesktopIdentity' '!macroend'
$init = Read-SourceBlock $configuration 'Function .onInit' 'FunctionEnd'
$validate = Read-SourceBlock $configuration 'Function ValidateSuperDesktopSelection' 'FunctionEnd'
$validateUninstall = Read-SourceBlock $configuration 'Function un.ValidateSuperDesktopOwnership' 'FunctionEnd'
$desktopSection = [regex]::Match($configuration, '(?m)^Section /o "SuperDesktop" SEC_SUPERDESKTOP').Value
if (!$desktopSection) { throw 'SuperDesktop must be an optional NSIS section.' }

$source = @"
Unicode True
!include "LogicLib.nsh"
!include "Sections.nsh"
!include "FileFunc.nsh"
Name "SuperDesktop component selection fixture"
RequestExecutionLevel user
SilentInstall silent
OutFile "$fixtureExe"
InstallDir "$work\default"
Var BundledDesktopInstalled
LangString SuperDesktopInstallConflict 1033 "Component conflict"
LangString SuperDesktopUnregisterFailed 1033 "Notification package removal failed"
!define SD_IDENTITY_REGISTER_PS1 "$identityFixture"
$normalize
$owner
$unregister
Section "SuperExplorer" SEC_MAIN
    SectionIn RO
    Call ValidateSuperDesktopSelection
    CreateDirectory "`$INSTDIR"
    FileOpen `$0 "`$INSTDIR\explorer.txt" w
    FileWrite `$0 "Explorer"
    FileClose `$0
    WriteUninstaller "`$INSTDIR\uninstall.exe"
SectionEnd
$desktopSection
    FileOpen `$0 "`$INSTDIR\desktop.txt" w
    FileWrite `$0 "Desktop"
    FileClose `$0
SectionEnd
$init
$validate
$validateUninstall
Section "Uninstall"
    Call un.ValidateSuperDesktopOwnership
    `${If} `$BundledDesktopInstalled == 1
        !insertmacro UnregisterSuperDesktopIdentity "`$INSTDIR"
        Delete "`$INSTDIR\desktop.txt"
    `${EndIf}
    Delete "`$INSTDIR\explorer.txt"
SectionEnd
"@
$source | Set-Content -LiteralPath $fixtureScript -Encoding utf8
& $MakeNsis /V2 /WX /INPUTCHARSET UTF8 $fixtureScript
if ($LASTEXITCODE -ne 0) { throw "Fixture compilation failed with exit code $LASTEXITCODE." }

$scenarios = @(
    @{ id = 'fresh-explorer'; registration = ''; owner = ''; legacy = $false; select = $false; desktop = $false; exit = 0 }
    @{ id = 'fresh-with-desktop'; registration = ''; owner = ''; legacy = $false; select = $true; desktop = $true; exit = 0 }
    @{ id = 'bundled-upgrade'; registration = 'target'; owner = 'SuperExplorer'; legacy = $false; select = $false; desktop = $true; exit = 0 }
    @{ id = 'legacy-upgrade'; registration = 'target'; owner = ''; legacy = $true; select = $false; desktop = $true; exit = 0 }
    @{ id = 'standalone-kept'; registration = 'outside'; owner = 'SuperDesktop'; legacy = $false; select = $false; desktop = $false; exit = 0 }
    @{ id = 'conflicting-addon'; registration = 'outside'; owner = 'SuperDesktop'; legacy = $false; select = $true; desktop = $false; exit = 1603 }
    @{ id = 'standalone-target'; registration = 'target'; owner = 'SuperDesktop'; legacy = $false; select = $false; desktop = $false; exit = 1603 }
)
$outside = (New-Item -ItemType Directory -Path (Join-Path $work 'existing desktop')).FullName
$existing = Join-Path $outside 'preserve.txt'
'Original SuperDesktop installation' | Set-Content -LiteralPath $existing

$reports = @(foreach ($case in $scenarios) {
    $target = Join-Path $work $case.id
    $registered = switch ($case.registration) {
        'target' { $target }
        'outside' { $outside }
        default { $null }
    }
    if ($case.legacy) { New-Item -ItemType Directory -Path $target | Out-Null }
    $environment = @{
        SUPERDESKTOP_FIXTURE_REGISTERED = $registered
        SUPERDESKTOP_FIXTURE_OWNER = $case.owner
        SUPERDESKTOP_FIXTURE_EXPLORER = if ($case.legacy) { $target } else { $null }
    }
    $installerArgs = @('/S')
    if ($case.select) { $installerArgs += '/SUPERDESKTOP' }
    $installerArgs += "/D=$target"
    $launch = @{
        FilePath = $fixtureExe
        ArgumentList = $installerArgs
        Environment = $environment
        WindowStyle = 'Hidden'
        PassThru = $true
    }
    $process = Start-Process @launch
    try {
        if (!$process.WaitForExit(6000)) { throw "Selection timed out for $($case.id)." }
        $explorer = Test-Path -LiteralPath (Join-Path $target 'explorer.txt') -PathType Leaf
        $desktop = Test-Path -LiteralPath (Join-Path $target 'desktop.txt') -PathType Leaf
        if ($process.ExitCode -ne $case.exit -or $explorer -ne ($case.exit -eq 0) -or $desktop -ne $case.desktop) {
            throw "Selection mismatch for $($case.id). Exit $($process.ExitCode), Explorer $explorer, Desktop $desktop. See $work."
        }
        [ordered]@{ scenario = $case.id; exit = $process.ExitCode; explorer = $explorer; desktop = $desktop }
    } finally {
        if (!$process.HasExited) { $process.Kill() }
        $process.Dispose()
    }
    if ($case.exit -eq 0) {
        if ($case.desktop) {
            $environment.SUPERDESKTOP_FIXTURE_REGISTERED = $target
            $environment.SUPERDESKTOP_FIXTURE_OWNER = 'SuperExplorer'
        }
        $launch.FilePath = Join-Path $target 'uninstall.exe'
        $launch.ArgumentList = @('/S', "_?=$target")
        $removedMarker = Join-Path $target 'identity-removed.txt'
        if ($case.id -eq 'bundled-upgrade') {
            $environment.SUPERDESKTOP_FIXTURE_UNREGISTER_FAIL = 'yes'
            $failedRemoval = Start-Process @launch
            try {
                if (!$failedRemoval.WaitForExit(6000) -or $failedRemoval.ExitCode -ne 1603 -or
                    !(Test-Path -LiteralPath (Join-Path $target 'desktop.txt')) -or
                    !(Test-Path -LiteralPath (Join-Path $target 'explorer.txt')) -or
                    (Test-Path -LiteralPath $removedMarker)) {
                    throw "Failed identity removal did not leave the installation intact. See $work."
                }
                [ordered]@{ scenario = 'notification-removal-failure'; exit = $failedRemoval.ExitCode; explorer = $true; desktop = $true }
            } finally {
                if (!$failedRemoval.HasExited) { $failedRemoval.Kill() }
                $failedRemoval.Dispose()
                $environment.SUPERDESKTOP_FIXTURE_UNREGISTER_FAIL = $null
            }
        }
        $uninstaller = Start-Process @launch
        try {
            if (!$uninstaller.WaitForExit(6000) -or $uninstaller.ExitCode -ne 0) {
                throw "Isolated uninstall failed for $($case.id). See $work."
            }
            foreach ($marker in 'explorer.txt','desktop.txt') {
                if (Test-Path -LiteralPath (Join-Path $target $marker)) {
                    throw "Isolated uninstall for $($case.id) left $marker. See $work."
                }
            }
            if ((Test-Path -LiteralPath $removedMarker) -ne $case.desktop) {
                throw "Uninstall for $($case.id) did not respect notification package ownership. See $work."
            }
            [ordered]@{ scenario = "$($case.id)-uninstall"; exit = $uninstaller.ExitCode; explorer = $false; desktop = $false }
        } finally {
            if (!$uninstaller.HasExited) { $uninstaller.Kill() }
            $uninstaller.Dispose()
        }
    }
})
if ((Get-Content -LiteralPath $existing) -ne 'Original SuperDesktop installation') {
    throw 'The existing standalone installation fixture changed.'
}
$reports | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $work 'report.json')
Write-Output "Component selection passed for $($reports.Count) scenarios. See $work."
