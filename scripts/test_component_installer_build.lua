local script_path = assert(arg[0], "missing script path")
local scripts_dir = assert(script_path:match("^(.*)[\\/]test_component_installer_build%.lua$"))
local root = scripts_dir:match("^(.*)[\\/]scripts$")
if not root and scripts_dir:lower() == "scripts" then root = "." end
assert(root, "script must be located under the workspace scripts directory")
package.path = root .. "/build/lib/?.lua;" .. package.path

local components = require("installer_components")
local sdk_version = require("sdk_version")

local function read_file(file_path)
    local file = assert(io.open(file_path, "rb"))
    local contents = assert(file:read("*a"))
    assert(file:close())
    return contents
end

local function write_file(file_path, contents)
    local file = assert(io.open(file_path, "wb"))
    assert(file:write(contents))
    assert(file:close())
end

local function assert_contains(text, value, label)
    assert(text:find(value, 1, true), label .. " missing: " .. value)
end

local function assert_not_contains(text, value, label)
    assert(not text:lower():find(value:lower(), 1, true), label .. " contains: " .. value)
end

local function expect_failure(label, expected, action)
    local ok, failure = pcall(action)
    assert(not ok, label .. " unexpectedly passed")
    assert(tostring(failure):find(expected, 1, true), label .. " wrong diagnostic: " .. tostring(failure))
end

expect_failure("missing Git repository", "無法讀取 Git 提交資訊", function()
    sdk_version.resolve(root .. "/target/missing-git-repository")
end)

local all = components.parse_options({ "--component", "all", "--check", "--no-launch" })
assert(all.component == "all" and all.include_superexplorer and all.include_superdesktop)
local formal_with_openspec_untracked = components.parse_options({
    "--component", "all", "--ignore-superdesktop-openspec-untracked",
})
assert(formal_with_openspec_untracked.ignore_superdesktop_openspec_untracked)
local explorer = components.parse_options({ "--component=superexplorer", "--allow-superexplorer-dirty" })
assert(explorer.include_superexplorer and not explorer.include_superdesktop and explorer.allow_superexplorer_dirty)
local auto_install_explorer = components.parse_options({
    "--component=superexplorer", "--allow-superexplorer-dirty", "--auto-install",
})
assert(auto_install_explorer.auto_install)
local desktop = components.parse_options({ "--component", "superdesktop", "--allow-superdesktop-dirty" })
assert(not desktop.include_superexplorer and desktop.include_superdesktop and desktop.allow_superdesktop_dirty)

expect_failure("missing component", "必須指定唯一", function() components.parse_options({ "--check" }) end)
expect_failure("unknown component", "必須指定唯一", function() components.parse_options({ "--component", "other" }) end)
expect_failure("conflicting component", "只能指定一個", function()
    components.parse_options({ "--component", "all", "--component", "superdesktop" })
end)
expect_failure("explorer allowance leak", "只能用於 superexplorer", function()
    components.parse_options({ "--component", "all", "--allow-superexplorer-dirty" })
end)
expect_failure("desktop allowance leak", "只能用於 superdesktop", function()
    components.parse_options({ "--component", "all", "--allow-superdesktop-dirty" })
end)
expect_failure("OpenSpec untracked allowance leak", "can only be used with --component all", function()
    components.parse_options({ "--component", "superdesktop", "--ignore-superdesktop-openspec-untracked" })
end)
expect_failure("auto-install formal leak", "只能用於 superexplorer", function()
    components.parse_options({ "--component", "all", "--auto-install" })
end)
expect_failure("auto-install desktop leak", "只能用於 superexplorer", function()
    components.parse_options({ "--component", "superdesktop", "--auto-install" })
end)

local openspec_untracked = table.concat({
    "?? openspec/changes/example/evidence/focused/stdout.log",
    "?? openspec/changes/example/evidence/focused/report.json",
    "?? openspec/changes/example/proposal.md",
}, "\n")
assert(components.filter_superdesktop_status(openspec_untracked, true) == "")
assert(components.filter_superdesktop_status(openspec_untracked, false) == openspec_untracked)
local test_results = table.concat({
    "?? utit-results/gui-taskbar-live/report.json",
    " M utit-results/gui-taskbar-live/summary.md",
    "?? utit-results\\gui-taskbar-live\\taskbar.png",
}, "\n")
assert(components.filter_superdesktop_status(test_results, true) == "")
assert(components.filter_superdesktop_status(test_results, false) == "")
local mixed_status = table.concat({
    "?? openspec/changes/example/evidence/focused/stdout.log",
    "?? utit-results/gui-taskbar-live/report.json",
    " M crates/taskbar-ui/src/start.rs",
    "?? openspec/changes/example/evidence/focused/report.json",
    "?? openspec/changes/example/proposal.md",
    "?? build/installer.log",
    " M openspec/changes/example/evidence/focused/tracked.log",
}, "\n")
assert(components.filter_superdesktop_status(mixed_status, true) == table.concat({
    " M crates/taskbar-ui/src/start.rs",
    "?? build/installer.log",
    " M openspec/changes/example/evidence/focused/tracked.log",
}, "\n"))

local hash = string.rep("a", 40)
local identity = {
    initialized = true,
    head = hash,
    declared_url = components.approved_superdesktop_url,
    configured_url = components.approved_superdesktop_url,
    origin_url = components.approved_superdesktop_url,
    mode = "160000",
    gitlink = hash,
    status = "",
}
assert(components.validate_submodule_identity(identity))
local function changed(key, value)
    local copy = {}
    for name, original in pairs(identity) do copy[name] = original end
    copy[key] = value
    return copy
end
expect_failure("missing initialization", "尚未初始化", function()
    components.validate_submodule_identity(changed("initialized", false))
end)
expect_failure("wrong origin", "origin 與核准 URL 不符", function()
    components.validate_submodule_identity(changed("origin_url", "https://example.invalid/SuperDesktop.git"))
end)
expect_failure("missing gitlink", "gitlink 缺失", function()
    components.validate_submodule_identity(changed("mode", "100644"))
end)
expect_failure("gitlink mismatch", "HEAD 與 parent gitlink 不符", function()
    components.validate_submodule_identity(changed("gitlink", string.rep("b", 40)))
end)
expect_failure("dirty formal source", "未提交的 product/build source", function()
    components.validate_submodule_identity(changed("status", " M crates/app/src/main.rs"))
end)

local pe_fixture = root .. "/target/component-installer-pe-fixture.exe"
write_file(pe_fixture, "MZ" .. string.rep("\0", 1022))
assert(components.validate_pe(pe_fixture, "fixture") == 1024)
write_file(pe_fixture, "NO" .. string.rep("\0", 1022))
expect_failure("invalid selected PE", "不是有效的 Windows 執行檔", function()
    components.validate_pe(pe_fixture, "fixture")
end)
assert(os.remove(pe_fixture))
expect_failure("missing selected PE", "不存在", function()
    components.validate_pe(pe_fixture, "fixture")
end)

local build = read_file(root .. "/build/build_install.lua")
local formal_batch = read_file(root .. "/build_install.bat")
local explorer_batch = read_file(root .. "/build_test_install.bat")
local desktop_batch = read_file(root .. "/build_desktop_test_install.bat")
local explorer_nsis = read_file(root .. "/installer/SuperExplorer.nsi")
local desktop_nsis = read_file(root .. "/installer/SuperDesktop.nsi")
local desktop_include = read_file(root .. "/installer/SuperDesktopFiles.nsh")

assert_contains(formal_batch, "--component all --ignore-superdesktop-openspec-untracked", "formal batch")
assert_contains(explorer_batch,
    "--component superexplorer --allow-superexplorer-dirty --auto-install", "explorer batch")
assert_contains(desktop_batch, "--component superdesktop --allow-superdesktop-dirty", "desktop batch")
assert_contains(build, 'if options.include_superexplorer then', "SuperExplorer selection")
assert_contains(build, 'if options.include_superdesktop then', "SuperDesktop selection")
assert_contains(build, '"--workspace", "--all-targets", "--release", "--locked", "--offline"',
    "SuperDesktop reproducible build")
assert_contains(build, '":(exclude)**/utit-results/**"', "generated test-result Rust exclusion")
assert_contains(build, '":(exclude)utit-results/**"', "SuperDesktop test-result status exclusion")
assert_contains(build, 'options.component == "superdesktop" and "SuperDesktop.nsi" or "SuperExplorer.nsi"',
    "NSIS mode selection")
assert_contains(build, 'if options.component ~= "superexplorer" then',
    "test installer skips NSIS")
assert_contains(build, '"-p", "explorer-setup"', "first-party setup crate build")
assert_contains(build, '{ superexplorer_inputs.INDEXED_SEARCH_EXE, "superexplorer-indexed-search.exe" }',
    "first-party setup includes indexed search")
assert_contains(explorer_nsis, 'File /oname=superexplorer-indexed-search.exe "${INDEXED_SEARCH_EXE}"',
    "combined setup includes indexed search")
assert_contains(desktop_include, 'File /oname=superdesktop-indexed-search.exe "${SD_INDEXED_SEARCH_EXE}"',
    "standalone SuperDesktop has its own indexed search helper")
assert_contains(build, '"--create-installer"', "first-party setup pack")
assert_contains(build, 'if options.auto_install and not options.no_launch then',
    "explicit SuperExplorer auto-install branch")
assert_contains(build, "silent-install-elevated.ps1", "elevated silent install helper")
local pack_at = assert(build:find('"--create-installer"', 1, true), "test installer pack missing")
local publish_at = assert(build:find("publish.apk(temporary_output, output)", 1, true),
    "installer publish missing")
local auto_install_at = assert(build:find("if options.auto_install and not options.no_launch then", 1, true),
    "auto-install branch missing")
assert(pack_at < publish_at and publish_at < auto_install_at,
    "test installer must be packed before publish and silent install")
local auto_install_block = assert(build:match(
    "if options%.auto_install and not options%.no_launch then(.-)elseif not options%.no_launch then"
), "auto-install block missing")
assert_contains(auto_install_block, "quiesce-superexplorer.ps1",
    "pre-install SuperExplorer quiesce helper")
assert_contains(auto_install_block, "ProgramW6432",
    "pre-install quiesce Program Files fallback")
assert_contains(auto_install_block, "silent-install-elevated.ps1",
    "auto-install uses elevated silent helper")
assert_contains(auto_install_block, "-InstallerPath",
    "elevated silent helper receives the packed installer")
local silent_helper = read_file(root .. "/installer/silent-install-elevated.ps1")
assert_contains(silent_helper, "RunAs", "elevated silent install must request UAC")
assert_contains(silent_helper, "/S", "elevated helper still uses silent setup")
assert_contains(silent_helper, "Test-Administrator",
    "elevated helper skips UAC when already admin")
local quiesce_at = assert(auto_install_block:find("quiesce-superexplorer.ps1", 1, true))
local silent_at = assert(auto_install_block:find("silent-install-elevated.ps1", 1, true))
assert(quiesce_at < silent_at, "SuperExplorer must be closed after packaging and before silent install")
assert_contains(auto_install_block, "pcall(start_verified_superexplorer",
    "failed auto-install still restarts SuperExplorer")
assert_contains(auto_install_block, "error(failure, 0)",
    "failed auto-install preserves the original error")
assert_contains(build, 'verify_installed_superexplorer(superexplorer_inputs, logs)',
    "installed binary identity gate")
assert_contains(build, 'start_verified_superexplorer(installed_executable, logs)',
    "installed SuperExplorer launch verification")
assert_contains(build, "0xc0000142", "DLL initialization failure diagnostic")
assert_contains(build, 'for _, view in ipairs({ "64", "32" }) do',
    "NSIS registry-view install directory resolver")
assert_not_contains(formal_batch, "--auto-install", "formal batch auto-install isolation")
assert_not_contains(desktop_batch, "--auto-install", "desktop batch auto-install isolation")
assert_contains(explorer_nsis, "!ifdef INCLUDE_SUPERDESKTOP", "combined installer guard")
assert_contains(explorer_nsis, 'Section /o "SuperDesktop" SEC_SUPERDESKTOP',
    "the fresh combined installer makes SuperDesktop optional")
assert_contains(explorer_nsis, '!insertmacro MUI_PAGE_COMPONENTS', "component picker")
assert_contains(explorer_nsis, '!insertmacro InstallSuperDesktopFiles "$INSTDIR" "SuperExplorer"',
    "combined install records its owner")
assert_contains(explorer_nsis, '${GetOptions} $0 "/SUPERDESKTOP" $1',
    "explicit silent component selection")
assert_contains(explorer_nsis, 'Call ValidateSuperDesktopSelection',
    "upgrade and silent selection validation")
assert_contains(explorer_nsis, '!insertmacro SelectSection ${SEC_SUPERDESKTOP}',
    "existing bundled upgrades select SuperDesktop")
assert_contains(explorer_nsis, 'If} $BundledDesktopInstalled == 1',
    "component operations are limited to the bundled install")
assert_contains(desktop_nsis, '!insertmacro InstallSuperDesktopFiles "$INSTDIR" "SuperDesktop"',
    "standalone install records its owner")
assert_contains(desktop_include, 'ReadSuperDesktopOwner DIRECTORY OWNER',
    "shared owner detection for upgrades")
assert_contains(explorer_nsis, '!insertmacro QuiesceSuperDesktopFiles "$INSTDIR"',
    "combined process quiescence")
assert_contains(explorer_nsis, '!insertmacro UninstallSuperDesktopFiles "$INSTDIR"', "combined uninstall")
assert_contains(explorer_nsis, '!define MUI_FINISHPAGE_RUN_FUNCTION LaunchSelectedPreview',
    "combined install finish follows the selected component")
assert_contains(explorer_nsis, '!insertmacro StartSuperDesktopTaskbar',
    "the installed SuperDesktop component replaces the taskbar")
assert_contains(explorer_nsis, 'Exec \'"$INSTDIR\\SuperExplorer.exe" ${APP_ARGS}\'',
    "an Explorer-only install offers to launch Explorer")
assert_contains(desktop_nsis, 'InstallDir "$PROGRAMFILES64\\${PRODUCT_NAME}"', "desktop install root")
assert_contains(desktop_nsis, '!insertmacro QuiesceSuperDesktopFiles "$INSTDIR"',
    "desktop process quiescence")
assert_contains(explorer_nsis, 'superexplorer-quiesce.exe', "embedded SuperExplorer process closer")
assert_contains(explorer_nsis, 'SetCompressor lzma', "non-solid LZMA for Defender heuristics")
assert_not_contains(explorer_nsis, 'ExecutionPolicy Bypass', "installer must not drop PowerShell Bypass")
assert_not_contains(explorer_nsis, 'SetCompressor /SOLID', "installer must not use SOLID compression")
assert_contains(desktop_include, 'superdesktop-process-closer.exe', "embedded process closer")
assert_contains(desktop_include, '${COMMAND} --install-dir "${TARGET}"', "exact install root quiescence")
assert_contains(desktop_include, 'CheckSuperDesktopProcesses "${TARGET}" quiesce-uninstall',
    "uninstall preflight verifies shell registration before removing files")
assert_contains(desktop_nsis, '!insertmacro QuiesceSuperDesktopUninstall "$INSTDIR"',
    "desktop uninstall preflight")
assert_contains(explorer_nsis, '!insertmacro QuiesceSuperDesktopUninstall "$INSTDIR"',
    "combined uninstall preflight")
assert_contains(desktop_nsis, '!define MUI_FINISHPAGE_RUN_FUNCTION StartInstalledTaskbar',
    "desktop installer finish launch")
assert_contains(desktop_nsis, '!insertmacro InstallSuperDesktopFiles "$INSTDIR" "SuperExplorer"',
    "desktop installer updates a bundled SuperDesktop in place")
assert_contains(desktop_include, 'Exec \'"$WINDIR\\explorer.exe" "$SMPROGRAMS\\SuperDesktop\\SuperDesktop.lnk"\'',
    "the finish page starts SuperDesktop without elevation")
assert_contains(desktop_include, 'quiesce-close --install-dir "${TARGET}"',
    "a running SuperDesktop can be closed after confirmation")
assert_contains(desktop_include,
    'CreateShortcut "$SMPROGRAMS\\SuperDesktop\\SuperDesktop.lnk" "${TARGET}\\superdesktop-app.exe" "--taskbar"',
    "start menu taskbar launch")
assert_contains(desktop_include,
    'CreateShortcut "$DESKTOP\\SuperDesktop.lnk" "${TARGET}\\superdesktop-app.exe" "--taskbar"',
    "desktop shortcut taskbar launch")
assert_contains(desktop_include,
    'CreateShortcut "$SMPROGRAMS\\SuperDesktop\\SuperDesktop Shell.lnk" "${TARGET}\\superdesktop-app.exe" "--shell"',
    "separate explicit shell launch")
assert_contains(desktop_include, 'Delete "$SMPROGRAMS\\SuperDesktop\\SuperDesktop Shell.lnk"',
    "uninstall removes the separate shell shortcut")
assert_contains(desktop_include, 'SetOutPath "$PLUGINSDIR\\superdesktop-payload"',
    "SuperDesktop payload is staged before modifying installed files")
assert_contains(desktop_include, '-PayloadDirectory "$PLUGINSDIR\\superdesktop-payload"',
    "notification identity registration owns the payload transaction")
for _, executable in ipairs({
    "superdesktop-app.exe", "superdesktop-guardian.exe", "shell-installer.exe",
    "shell-provider-host.exe", "notification-area-host.exe", "taskbar-state-host.exe",
    "taskbar_band_hook.dll",
}) do
    assert_contains(desktop_include, executable, "desktop shared file set")
end
assert_not_contains(desktop_nsis, "SuperExplorer.exe", "desktop-only NSIS")
assert_not_contains(desktop_nsis, "PLUGIN_", "desktop-only NSIS")
for _, forbidden in ipairs({ "--apply", "Winlogon", "SetRebootFlag", "Reboot", "taskkill", "Stop-Process", "shutdown.exe" }) do
    assert_not_contains(desktop_include, forbidden, "SuperDesktop shared NSIS safety")
    assert_not_contains(desktop_nsis, forbidden, "SuperDesktop-only NSIS safety")
end

local report_path = arg[1]
if report_path then
    write_file(report_path, [[{
  "schema": "component-installer-fixtures/v1",
  "result": "passed",
  "mode_success_cases": 3,
  "mode_negative_cases": 5,
  "submodule_success_cases": 1,
  "submodule_negative_cases": 5,
  "pe_success_cases": 1,
  "pe_negative_cases": 2,
  "component_isolation": "passed",
  "shell_safety": "passed"
}
]])
end

print("Component installer build fixtures PASS")
