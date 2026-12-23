!ifndef SUPERDESKTOP_FILES_NSH
!define SUPERDESKTOP_FILES_NSH

!ifndef SD_APP_EXE
    !error "SD_APP_EXE must be provided by build_install.lua"
!endif
!ifndef SD_GUARDIAN_EXE
    !error "SD_GUARDIAN_EXE must be provided by build_install.lua"
!endif
!ifndef SD_INSTALLER_EXE
    !error "SD_INSTALLER_EXE must be provided by build_install.lua"
!endif
!ifndef SD_PROVIDER_EXE
    !error "SD_PROVIDER_EXE must be provided by build_install.lua"
!endif
!ifndef SD_NOTIFICATION_EXE
    !error "SD_NOTIFICATION_EXE must be provided by build_install.lua"
!endif
!ifndef SD_STATUS_EXE
    !error "SD_STATUS_EXE must be provided by build_install.lua"
!endif
!ifndef SD_TASKBAR_STATE_EXE
    !error "SD_TASKBAR_STATE_EXE must be provided by build_install.lua"
!endif
!ifndef SD_IDENTITY_MSIX
    !error "SD_IDENTITY_MSIX must be provided by build_install.lua"
!endif
!ifndef SD_IDENTITY_CER
    !error "SD_IDENTITY_CER must be provided by build_install.lua"
!endif
!ifndef SD_IDENTITY_REGISTER_PS1
    !error "SD_IDENTITY_REGISTER_PS1 must be provided by build_install.lua"
!endif

!define SUPERDESKTOP_PRODUCT_KEY "Software\SuperDesktop"
!define SUPERDESKTOP_UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperDesktop"

!macro SuperDesktopInstallLanguages
    LangString SuperDesktopPreviewAction ${LANG_ENGLISH} "Replace the Windows taskbar with SuperDesktop now"
    LangString SuperDesktopPreviewAction ${LANG_TRADCHINESE} "立即用 SuperDesktop 取代 Windows 工作列"
    LangString SuperDesktopPreviewAction ${LANG_SIMPCHINESE} "立即用 SuperDesktop 取代 Windows 任务栏"
    LangString SuperDesktopShellDescription ${LANG_ENGLISH} "Use SuperDesktop as the Windows shell"
    LangString SuperDesktopShellDescription ${LANG_TRADCHINESE} "讓 SuperDesktop 接管 Windows 桌面"
    LangString SuperDesktopShellDescription ${LANG_SIMPCHINESE} "让 SuperDesktop 接管 Windows 桌面"
    LangString SuperDesktopTaskbarDescription ${LANG_ENGLISH} "Replace the Windows taskbar and keep the Windows desktop"
    LangString SuperDesktopTaskbarDescription ${LANG_TRADCHINESE} "取代 Windows 工作列，保留 Windows 桌面"
    LangString SuperDesktopTaskbarDescription ${LANG_SIMPCHINESE} "取代 Windows 任务栏，保留 Windows 桌面"
    LangString SuperDesktopCloseRunning ${LANG_ENGLISH} "SuperDesktop is running. Close it now and continue? The Windows taskbar returns first."
    LangString SuperDesktopCloseRunning ${LANG_TRADCHINESE} "SuperDesktop 正在執行。要現在關閉並繼續嗎？會先恢復 Windows 工作列。"
    LangString SuperDesktopCloseRunning ${LANG_SIMPCHINESE} "SuperDesktop 正在运行。要现在关闭并继续吗？会先恢复 Windows 任务栏。"
    LangString SuperDesktopInstallConflict ${LANG_ENGLISH} "SuperDesktop already belongs to another installation. Use that installer to update it, or uninstall it before selecting a different installation."
    LangString SuperDesktopInstallConflict ${LANG_TRADCHINESE} "SuperDesktop 已屬於另一套安裝。請使用原安裝程式更新，或解除安裝後再選擇其他安裝方式。"
    LangString SuperDesktopInstallConflict ${LANG_SIMPCHINESE} "SuperDesktop 已属于另一套安装。请使用原安装程序更新，或卸载后再选择其他安装方式。"
    LangString SuperDesktopUnregisterFailed ${LANG_ENGLISH} "Could not remove the SuperDesktop notification package. The installation files have been kept."
    LangString SuperDesktopUnregisterFailed ${LANG_TRADCHINESE} "無法移除 SuperDesktop 通知套件，已保留安裝檔案。"
    LangString SuperDesktopUnregisterFailed ${LANG_SIMPCHINESE} "无法移除 SuperDesktop 通知套件，已保留安装文件。"
!macroend

; The installer is elevated. The running Explorer starts the program with the
; normal rights of the user.
!macro StartSuperDesktopTaskbar
    Exec '"$WINDIR\explorer.exe" "$SMPROGRAMS\SuperDesktop\SuperDesktop.lnk"'
!macroend

!macro CheckSuperDesktopProcesses TARGET COMMAND
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File /oname=superdesktop-process-closer.exe "${SD_INSTALLER_EXE}"
    nsExec::ExecToStack '"$PLUGINSDIR\superdesktop-process-closer.exe" ${COMMAND} --install-dir "${TARGET}"'
    Pop $0
    Pop $1
    !if "${COMMAND}" == "quiesce"
        ${If} $0 == 5
            ; SuperDesktop restores Explorer and the Windows taskbar when it closes.
            ${If} ${Cmd} `MessageBox MB_ICONQUESTION|MB_YESNO "$(SuperDesktopCloseRunning)" /SD IDYES IDYES`
                DetailPrint "Closing the running SuperDesktop."
                nsExec::ExecToStack '"$PLUGINSDIR\superdesktop-process-closer.exe" quiesce-close --install-dir "${TARGET}"'
                Pop $0
                Pop $1
            ${EndIf}
        ${EndIf}
    !endif
    ${If} $0 != 0
        DetailPrint "Unable to close running SuperExplorer/SuperDesktop processes: exit=$0 $1"
        SetErrorLevel 1603
        MessageBox MB_ICONSTOP|MB_OK "無法安全更新或移除 SuperDesktop。請關閉試用，或在工作列選擇回到預設 Explorer，然後再試一次。$\r$\n$\r$\n$1" /SD IDOK
        Abort
    ${EndIf}
    DetailPrint "Running SuperExplorer/SuperDesktop processes closed and verified: $1"
!macroend

!macro NormalizeSuperDesktopDirectory OUTPUT INPUT
    Push $9
    StrCpy $9 "${INPUT}"
    GetFullPathName ${OUTPUT} "$9"
    ${If} ${OUTPUT} == ""
        ; Fresh targets and stale registrations may not exist on disk.
        StrCpy ${OUTPUT} "$9"
    ${EndIf}
    Pop $9
!macroend

!macro ReadSuperDesktopOwner DIRECTORY OWNER
    ReadRegStr ${DIRECTORY} HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallDir"
    StrCpy ${OWNER} ""
    ${If} ${DIRECTORY} != ""
        !insertmacro NormalizeSuperDesktopDirectory ${DIRECTORY} "${DIRECTORY}"
        ReadRegStr ${OWNER} HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallOwner"
        ${If} ${OWNER} == ""
            ; Older builds recorded the shared path without an owner.
            ReadRegStr ${OWNER} HKLM "Software\SuperExplorer" "InstallDir"
            ${If} ${OWNER} != ""
                !insertmacro NormalizeSuperDesktopDirectory ${OWNER} "${OWNER}"
            ${EndIf}
            ${If} ${OWNER} == ${DIRECTORY}
                StrCpy ${OWNER} "SuperExplorer"
            ${Else}
                StrCpy ${OWNER} "SuperDesktop"
            ${EndIf}
        ${EndIf}
    ${EndIf}
    ClearErrors
!macroend

!macro QuiesceSuperDesktopFiles TARGET
    !insertmacro CheckSuperDesktopProcesses "${TARGET}" quiesce
!macroend

!macro QuiesceSuperDesktopUninstall TARGET
    !insertmacro CheckSuperDesktopProcesses "${TARGET}" quiesce-uninstall
!macroend

!macro InstallSuperDesktopFiles TARGET OWNER
    CreateDirectory "${TARGET}"
    InitPluginsDir
    SetOutPath "$PLUGINSDIR\superdesktop-payload"
    SetOverwrite on
    File /oname=superdesktop-app.exe "${SD_APP_EXE}"
    File /oname=superdesktop-guardian.exe "${SD_GUARDIAN_EXE}"
    File /oname=shell-installer.exe "${SD_INSTALLER_EXE}"
    File /oname=shell-provider-host.exe "${SD_PROVIDER_EXE}"
    File /oname=notification-area-host.exe "${SD_NOTIFICATION_EXE}"
    File /oname=system-status-host.exe "${SD_STATUS_EXE}"
    File /oname=taskbar-state-host.exe "${SD_TASKBAR_STATE_EXE}"
    File /oname=taskbar_band_hook.dll "${SD_TASKBAR_BAND_HOOK_DLL}"
    !if "${OWNER}" == "SuperDesktop"
        File /oname=superdesktop-indexed-search.exe "${SD_INDEXED_SEARCH_EXE}"
    !endif
    File /oname=SuperDesktop.WindowsShell.msix "${SD_IDENTITY_MSIX}"
    File /oname=SuperDesktop.WindowsShell.cer "${SD_IDENTITY_CER}"
    File /oname=register-windows-identity-package.ps1 "${SD_IDENTITY_REGISTER_PS1}"

    nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\superdesktop-payload\register-windows-identity-package.ps1" -PackagePath "$PLUGINSDIR\superdesktop-payload\SuperDesktop.WindowsShell.msix" -InstallDirectory "${TARGET}" -CertificatePath "$PLUGINSDIR\superdesktop-payload\SuperDesktop.WindowsShell.cer" -PayloadDirectory "$PLUGINSDIR\superdesktop-payload"'
    Pop $0
    Pop $1
    ${If} $0 != 0
        DetailPrint "SuperDesktop Windows notification identity registration failed: exit=$0 $1"
        SetErrorLevel 1603
        MessageBox MB_ICONSTOP|MB_OK "無法註冊 SuperDesktop 的 Windows 通知事件權限：$1" /SD IDOK
        Abort
    ${EndIf}
    DetailPrint "SuperDesktop Windows notification identity registered."
    SetOutPath "${TARGET}"

    CreateDirectory "$SMPROGRAMS\SuperDesktop"
    CreateShortcut "$SMPROGRAMS\SuperDesktop\SuperDesktop.lnk" "${TARGET}\superdesktop-app.exe" "--taskbar" "" 0 SW_SHOWNORMAL "" "$(SuperDesktopTaskbarDescription)"
    CreateShortcut "$DESKTOP\SuperDesktop.lnk" "${TARGET}\superdesktop-app.exe" "--taskbar" "" 0 SW_SHOWNORMAL "" "$(SuperDesktopTaskbarDescription)"
    CreateShortcut "$SMPROGRAMS\SuperDesktop\SuperDesktop Preview.lnk" "${TARGET}\superdesktop-app.exe" "--preview"
    CreateShortcut "$SMPROGRAMS\SuperDesktop\SuperDesktop Shell.lnk" "${TARGET}\superdesktop-app.exe" "--shell" "" 0 SW_SHOWNORMAL "" "$(SuperDesktopShellDescription)"
    ; Earlier builds had a second shortcut for the same mode.
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop Taskbar.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop 工作列.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop 任务栏.lnk"

    WriteRegStr HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallDir" "${TARGET}"
    WriteRegStr HKLM "${SUPERDESKTOP_PRODUCT_KEY}" "InstallOwner" "${OWNER}"
    !if "${OWNER}" == "SuperDesktop"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "DisplayName" "SuperDesktop"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "Publisher" "Damody"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "URLInfoAbout" "https://github.com/damody/SuperDesktop"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "InstallLocation" "${TARGET}"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "DisplayIcon" "${TARGET}\superdesktop-app.exe"
        WriteRegStr HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "UninstallString" "$\"${TARGET}\Uninstall.exe$\""
        WriteRegDWORD HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "NoModify" 1
        WriteRegDWORD HKLM "${SUPERDESKTOP_UNINSTALL_KEY}" "NoRepair" 1
    !else
        DeleteRegKey HKLM "${SUPERDESKTOP_UNINSTALL_KEY}"
    !endif
!macroend

!macro UnregisterSuperDesktopIdentity TARGET
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File /oname=register-windows-identity-package.ps1 "${SD_IDENTITY_REGISTER_PS1}"
    nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\register-windows-identity-package.ps1" -Unregister -InstallDirectory "${TARGET}"'
    Pop $0
    Pop $1
    ${If} $0 != 0
        DetailPrint "SuperDesktop notification identity removal failed: exit=$0 $1"
        SetErrorLevel 1603
        MessageBox MB_ICONSTOP|MB_OK "$(SuperDesktopUnregisterFailed)$\r$\n$\r$\n$1" /SD IDOK
        Abort
    ${EndIf}
!macroend

!macro UninstallSuperDesktopFiles TARGET
    Delete "$DESKTOP\SuperDesktop.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop Shell.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop Preview.lnk"
    ; The display language can differ from the one used during installation.
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop Taskbar.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop 工作列.lnk"
    Delete "$SMPROGRAMS\SuperDesktop\SuperDesktop 任务栏.lnk"
    RMDir "$SMPROGRAMS\SuperDesktop"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "SuperDesktop"
    Delete "${TARGET}\superdesktop-app.exe"
    Delete "${TARGET}\superdesktop-guardian.exe"
    Delete "${TARGET}\shell-installer.exe"
    Delete "${TARGET}\shell-provider-host.exe"
    Delete "${TARGET}\notification-area-host.exe"
    Delete "${TARGET}\system-status-host.exe"
    Delete "${TARGET}\taskbar-state-host.exe"
    Delete "${TARGET}\taskbar_band_hook.dll"
    Delete "${TARGET}\superdesktop-indexed-search.exe"
    Delete "${TARGET}\SuperDesktop.WindowsShell.msix"
    Delete "${TARGET}\SuperDesktop.WindowsShell.cer"
    Delete "${TARGET}\register-windows-identity-package.ps1"
    DeleteRegKey HKLM "${SUPERDESKTOP_UNINSTALL_KEY}"
    DeleteRegKey HKLM "${SUPERDESKTOP_PRODUCT_KEY}"
!macroend

!endif
