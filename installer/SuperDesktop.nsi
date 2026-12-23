Unicode True

!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifdef GENERATED_DEFINES
    !include "${GENERATED_DEFINES}"
!endif

!ifndef APP_VERSION
    !error "APP_VERSION must be provided by build_install.lua"
!endif
!ifndef OUTPUT_FILE
    !error "OUTPUT_FILE must be provided by build_install.lua"
!endif
!ifndef OUTPUT_BASENAME
    !error "OUTPUT_BASENAME must be provided by build_install.lua"
!endif
!ifndef SD_INDEXED_SEARCH_EXE
    !error "SD_INDEXED_SEARCH_EXE must be provided by build_install.lua"
!endif

!include "SuperDesktopFiles.nsh"

!define PRODUCT_NAME "SuperDesktop"
!define PRODUCT_PUBLISHER "Damody"

Name "${PRODUCT_NAME}"
OutFile "${OUTPUT_FILE}"
InstallDir "$PROGRAMFILES64\${PRODUCT_NAME}"
InstallDirRegKey HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallDir"
RequestExecutionLevel admin
SetCompressor lzma
ManifestDPIAware true

VIProductVersion "${APP_VERSION}"
VIAddVersionKey /LANG=1033 "ProductName" "${PRODUCT_NAME}"
VIAddVersionKey /LANG=1033 "FileDescription" "${PRODUCT_NAME} installer"
VIAddVersionKey /LANG=1033 "CompanyName" "${PRODUCT_PUBLISHER}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "${PRODUCT_PUBLISHER}"
VIAddVersionKey /LANG=1033 "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=1033 "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=1033 "InternalName" "SuperDesktopSetup"
VIAddVersionKey /LANG=1033 "OriginalFilename" "${OUTPUT_BASENAME}"

!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION StartInstalledTaskbar
!define MUI_FINISHPAGE_RUN_TEXT "$(SuperDesktopPreviewAction)"
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipDirectoryForBundledInstall
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "TradChinese"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro SuperDesktopInstallLanguages

!macro ValidateStandaloneSuperDesktopOwnership
    !insertmacro ReadSuperDesktopOwner $4 $5
    ${If} $4 != ""
        !insertmacro NormalizeSuperDesktopDirectory $6 "$INSTDIR"
        ${If} $4 != $6
        ${OrIf} $5 != "SuperDesktop"
            SetErrorLevel 1603
            MessageBox MB_ICONSTOP|MB_OK "$(SuperDesktopInstallConflict)" /SD IDOK
            Abort
        ${EndIf}
    ${EndIf}
!macroend

Var UpdatesBundledInstall

; SuperDesktop can also come from the SuperExplorer installer. This installer
; then updates only the SuperDesktop files and leaves the rest to its owner.
!macro DetectBundledSuperDesktop
    StrCpy $UpdatesBundledInstall 0
    !insertmacro ReadSuperDesktopOwner $4 $5
    ${If} $4 != ""
    ${AndIf} $5 == "SuperExplorer"
        StrCpy $UpdatesBundledInstall 1
        StrCpy $INSTDIR $4
    ${EndIf}
!macroend

Function .onInit
    !insertmacro DetectBundledSuperDesktop
FunctionEnd

Function SkipDirectoryForBundledInstall
    ${If} $UpdatesBundledInstall == 1
        Abort
    ${EndIf}
FunctionEnd

Function StartInstalledTaskbar
    !insertmacro StartSuperDesktopTaskbar
FunctionEnd

Section "SuperDesktop" SEC_MAIN
    SetShellVarContext current
    !insertmacro DetectBundledSuperDesktop
    ${If} $UpdatesBundledInstall == 0
        !insertmacro ValidateStandaloneSuperDesktopOwnership
    ${EndIf}
    !insertmacro QuiesceSuperDesktopFiles "$INSTDIR"
    ${If} $UpdatesBundledInstall == 1
        !insertmacro InstallSuperDesktopFiles "$INSTDIR" "SuperExplorer"
    ${Else}
        !insertmacro InstallSuperDesktopFiles "$INSTDIR" "SuperDesktop"
        WriteUninstaller "$INSTDIR\Uninstall.exe"
    ${EndIf}
SectionEnd

Section "Uninstall"
    SetShellVarContext current
    !insertmacro ValidateStandaloneSuperDesktopOwnership
    !insertmacro QuiesceSuperDesktopUninstall "$INSTDIR"
    !insertmacro UnregisterSuperDesktopIdentity "$INSTDIR"
    !insertmacro UninstallSuperDesktopFiles "$INSTDIR"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
SectionEnd
