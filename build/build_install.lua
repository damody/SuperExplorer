-- 建置 SuperExplorer 發行版執行檔，並使用 NSIS 封裝安裝程式。
local script_dir = assert(
    arg[0]:match("^(.*)[\\/]build_install%.lua$"),
    "build_install.lua 必須從 build 目錄執行"
)
package.path = script_dir .. "/lib/?.lua;" .. package.path
package.cpath = script_dir .. "/tools/lua/?.dll;" .. package.cpath

local fs = require("fs")
local lfs = require("lfs")
local path_util = require("path")
local process = require("process")
local publish = require("publish")
local sdk_version = require("sdk_version")
local installer_components = require("installer_components")
local finalize_superexplorer = require("finalize_superexplorer")

if script_dir == "build" then
    script_dir = path_util.join(lfs.currentdir(), "build")
end

local root = assert(
    script_dir:match("^(.*)[\\/]build$"),
    "build_install.lua 必須位於版本庫根目錄下的 build 目錄"
)

local function path(...)
    return path_util.join(...)
end

local function require_file(file_path, description)
    if lfs.attributes(file_path, "mode") ~= "file" then
        error((description or "必要檔案") .. "不存在：" .. file_path, 0)
    end
    return file_path
end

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

local function newest_sepack(directory, bundle_id)
    local selected, selected_time
    for name in lfs.dir(directory) do
        if name:match("%-" .. bundle_id:gsub("([^%w])", "%%%1") .. "%.sepack$") then
            local candidate = path(directory, name)
            local modified = lfs.attributes(candidate, "modification")
            if modified and (not selected_time or modified > selected_time or (modified == selected_time and candidate < selected)) then
                selected, selected_time = candidate, modified
            end
        end
    end
    return selected
end

local function commit_version()
    local metadata = sdk_version.resolve(root)
    local year, month, day = metadata.iso_date:match("^(%d%d%d%d)%-(%d%d)%-(%d%d)$")
    if not year then error("無法從 HEAD commit 日期產生安裝程式版本", 0) end
    return string.format("1.%d.%d.%d", tonumber(year), tonumber(month), tonumber(day))
end

local function reject_uncommitted_rust(logs)
    local status_log = path(logs, "installer-rust-status.log")
    process.run({
        stage = "檢查 Rust 原始碼是否已提交",
        exe = "git.exe",
        args = {
            "status", "--porcelain=v1", "--untracked-files=all", "--",
            "*.rs",
            ":(exclude)sdk/**",
            ":(exclude)openspec/**/evidence/**",
            ":(exclude)**/utit-results/**",
        },
        cwd = root,
        log_path = status_log,
    })

    local dirty = {}
    for line in read_file(status_log):gmatch("[^\r\n]+") do
        dirty[#dirty + 1] = line
    end
    if #dirty > 0 then
        error(
            "下列 Rust 原始碼尚未提交，禁止編譯安裝程式：\n  "
                .. table.concat(dirty, "\n  "),
            0
        )
    end
end

local function strip_quotes(value)
    return value:match('^%s*"(.-)"%s*$') or value:match("^%s*(.-)%s*$")
end

local function find_on_path(executable)
    for directory in (os.getenv("PATH") or ""):gmatch("[^;]+") do
        local candidate = path(strip_quotes(directory), executable)
        if lfs.attributes(candidate, "mode") == "file" then return candidate end
    end
end

local function find_makensis()
    local candidates = { find_on_path("makensis.exe") }
    for _, environment_name in ipairs({ "ProgramFiles(x86)", "ProgramFiles" }) do
        local base = os.getenv(environment_name)
        if base and base ~= "" then
            candidates[#candidates + 1] = path(base, "NSIS", "makensis.exe")
        end
    end
    for _, candidate in ipairs(candidates) do
        if candidate and lfs.attributes(candidate, "mode") == "file" then return candidate end
    end
    error("在 PATH 與標準 NSIS 安裝目錄中都找不到 makensis.exe", 0)
end

local function parse_options()
    return installer_components.parse_options(arg)
end

local function run_capture(stage, cwd, log_path, args, echo_output)
    process.run({
        stage = stage,
        exe = "git.exe",
        args = args,
        cwd = cwd,
        log_path = log_path,
        echo_output = echo_output,
    })
    return read_file(log_path):match("^%s*(.-)%s*$")
end

local function admit_superdesktop(superdesktop_root, logs, formal, ignore_openspec_untracked)
    require_file(path(superdesktop_root, "Cargo.toml"), "SuperDesktop Cargo manifest")
    if not lfs.attributes(path(superdesktop_root, ".git")) then
        error("SuperDesktop submodule 尚未初始化", 0)
    end
    local head = run_capture(
        "讀取 SuperDesktop HEAD", superdesktop_root,
        path(logs, "installer-superdesktop-head.log"), { "rev-parse", "HEAD" }
    )
    if not head:match("^[0-9a-fA-F]+$") then error("SuperDesktop HEAD 無效", 0) end
    if not formal then return head end

    local declared_url = run_capture(
        "讀取 SuperDesktop .gitmodules URL", root,
        path(logs, "installer-superdesktop-declared-url.log"),
        { "config", "-f", ".gitmodules", "--get", "submodule.SuperDesktop.url" }
    )
    local configured_url = run_capture(
        "讀取 SuperDesktop submodule URL", root,
        path(logs, "installer-superdesktop-configured-url.log"),
        { "config", "--get", "submodule.SuperDesktop.url" }
    )
    local origin_url = run_capture(
        "讀取 SuperDesktop origin", superdesktop_root,
        path(logs, "installer-superdesktop-origin.log"), { "remote", "get-url", "origin" }
    )
    local tree_entry = run_capture(
        "讀取 SuperDesktop parent gitlink", root,
        path(logs, "installer-superdesktop-gitlink.log"), { "ls-files", "--stage", "--", "SuperDesktop" }
    )
    local mode, gitlink = tree_entry:match("^(%d+)%s+([0-9a-fA-F]+)%s+0%s+SuperDesktop$")
    local status = run_capture(
        "檢查 SuperDesktop 原始碼是否已提交", superdesktop_root,
        path(logs, "installer-superdesktop-status.log"),
        {
            "status", "--porcelain=v1", "--untracked-files=all", "--", ".",
            ":(exclude)utit-results/**",
        },
        false
    )
    status = installer_components.filter_superdesktop_status(status, ignore_openspec_untracked)
    installer_components.validate_submodule_identity({
        initialized = true,
        head = head,
        declared_url = declared_url,
        configured_url = configured_url,
        origin_url = origin_url,
        mode = mode,
        gitlink = gitlink,
        status = status,
    })
    return head
end

local function validate_executable(file_path, description)
    return installer_components.validate_pe(file_path, description)
end

local function query_superexplorer_install_directory(logs)
    for _, view in ipairs({ "64", "32" }) do
        local log_path = path(logs, "installer-superexplorer-install-dir-reg" .. view .. ".log")
        local ok = pcall(process.run, {
            stage = "讀取 SuperExplorer 實際安裝目錄（registry " .. view .. "-bit view）",
            exe = path(assert(os.getenv("SystemRoot")), "System32", "reg.exe"),
            args = { "query", "HKLM\\Software\\SuperExplorer", "/v", "InstallDir", "/reg:" .. view },
            cwd = root,
            log_path = log_path,
            echo_output = false,
        })
        if ok then
            local install_dir = read_file(log_path):match("InstallDir%s+REG_SZ%s+([^\r\n]+)")
            if install_dir and not install_dir:match("^%s*$") then
                return install_dir:match("^%s*(.-)%s*$")
            end
        end
    end
    error("安裝完成後無法從HKLM\\Software\\SuperExplorer讀取InstallDir（已檢查64與32-bit view）", 0)
end

local function sha256(file_path, description, logs, suffix)
    require_file(file_path, description)
    local log_path = path(logs, "installer-sha256-" .. suffix .. ".log")
    process.run({
        stage = "計算 " .. description .. " SHA-256",
        exe = path(assert(os.getenv("SystemRoot")), "System32", "certutil.exe"),
        args = { "-hashfile", file_path, "SHA256" },
        cwd = root,
        log_path = log_path,
        echo_output = false,
    })
    for line in read_file(log_path):gmatch("[^\r\n]+") do
        local compact = line:gsub("%s+", "")
        if compact:match("^[0-9a-fA-F]+$") and #compact == 64 then return compact:upper() end
    end
    error("無法解析 " .. description .. " SHA-256：" .. file_path, 0)
end

local function powershell_exe()
    return path(assert(os.getenv("SystemRoot")), "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
end

local function capture_powershell(stage, logs, suffix, command)
    local log_path = path(logs, "installer-superexplorer-" .. suffix .. ".log")
    local ok = pcall(process.run, {
        stage = stage,
        exe = powershell_exe(),
        args = {
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command,
        },
        cwd = root,
        log_path = log_path,
        echo_output = false,
    })
    if not ok then
        return "", log_path
    end
    return read_file(log_path), log_path
end

local function wait_for_windows_shell(logs)
    for _ = 1, 20 do
        local output = capture_powershell(
            "等待 Windows 桌面 explorer.exe",
            logs,
            "windows-shell",
            "if (Get-CimInstance Win32_Process -Filter \"Name='explorer.exe'\") { 'ready' }"
        )
        if output:find("ready", 1, true) then
            return
        end
        os.execute("ping.exe -n 2 127.0.0.1 >nul")
    end
    error("Windows 桌面 explorer.exe 尚未就緒，無法啟動 SuperExplorer（常見於 0xc0000142 DLL 初始化失敗）", 0)
end

local function running_superexplorer_pids(exe_path, logs)
    local escaped = exe_path:gsub("'", "''")
    local output = capture_powershell(
        "查詢已安裝 SuperExplorer 行程",
        logs,
        "running-pids",
        string.format(
            "$expected = [IO.Path]::GetFullPath('%s'); Get-CimInstance Win32_Process -Filter \"Name='SuperExplorer.exe'\" | ForEach-Object { if ($_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $expected)) { $_.ProcessId } }",
            escaped
        )
    )
    local pids = {}
    for id in output:gmatch("%d+") do
        pids[#pids + 1] = id
    end
    return pids
end

local function start_verified_superexplorer(exe_path, logs)
    wait_for_windows_shell(logs)
    local install_dir = assert(exe_path:match("^(.*)[\\/][^\\/]+$"), "無法解析 SuperExplorer 安裝目錄")
    local explorer = path(assert(os.getenv("SystemRoot")), "explorer.exe")
    process.start({
        stage = "啟動已驗證的 SuperExplorer 安裝版",
        exe = explorer,
        args = { exe_path },
        cwd = install_dir,
    })
    for _ = 1, 10 do
        os.execute("ping.exe -n 2 127.0.0.1 >nul")
        if #running_superexplorer_pids(exe_path, logs) > 0 then
            return
        end
    end
    error(
        "已安裝的 SuperExplorer.exe 啟動後未保持執行。Windows 0xc0000142 通常是 DLL 初始化失敗：請確認桌面 explorer.exe 正常、已安裝 VC++ x64 runtime，再重試。",
        0
    )
end

local function verify_installed_superexplorer(superexplorer_inputs, logs)
    local install_dir = query_superexplorer_install_directory(logs)
    local required = {
        { define = "APP_EXE", name = "SuperExplorer.exe", suffix = "superexplorer" },
        { define = "BROKER_EXE", name = "explorer-extension-broker.exe", suffix = "broker" },
        { define = "WORKER_EXE", name = "explorer-extension-worker.exe", suffix = "worker" },
        { define = "SHELL_REVEAL_EXE", name = "superexplorer-shell-reveal.exe", suffix = "shell-reveal" },
        { define = "INDEXED_SEARCH_EXE", name = "superexplorer-indexed-search.exe", suffix = "indexed-search" },
    }
    for _, binary in ipairs(required) do
        local source = superexplorer_inputs[binary.define]
        local installed = path(install_dir, binary.name)
        local source_hash = sha256(source, "release " .. binary.name, logs, binary.suffix .. "-release")
        local installed_hash = sha256(installed, "installed " .. binary.name, logs, binary.suffix .. "-installed")
        if source_hash ~= installed_hash then
            error(string.format(
                "安裝版 %s 與本次release不一致：release=%s installed=%s",
                binary.name, source_hash, installed_hash
            ), 0)
        end
        print(string.format("[驗證] %s SHA-256一致：%s", binary.name, installed_hash))
    end
    return path(install_dir, "SuperExplorer.exe")
end

local function main()
    local options = parse_options()
    local version = commit_version()
    local logs = path(script_dir, "logs")
    local superdesktop_root = path(root, "SuperDesktop")

    print("SuperExplorer / SuperDesktop 安裝程式建置")
    print("版本庫：" .. root)
    print("版本：" .. version)
    print("元件模式：" .. options.component)
    print("Lua 執行環境：" .. tostring(arg[-1]))

    fs.mkdir_p(logs)
    if options.component == "all" then
        reject_uncommitted_rust(logs)
    end

    local makensis, nsis_script
    if options.component ~= "superexplorer" then
        makensis = find_makensis()
        nsis_script = require_file(path(root, "installer", options.component == "superdesktop" and "SuperDesktop.nsi" or "SuperExplorer.nsi"), "NSIS 腳本")
    else
        require_file(path(root, "crates", "explorer-setup", "Cargo.toml"), "first-party SuperExplorer setup crate")
    end
    if options.include_superdesktop then
        require_file(path(root, "installer", "SuperDesktopFiles.nsh"), "SuperDesktop NSIS 共用檔")
        admit_superdesktop(
            superdesktop_root,
            logs,
            options.component == "all",
            options.ignore_superdesktop_openspec_untracked
        )
    end

    local plugin_specs = {}
    local superexplorer_inputs = {}
    if options.include_superexplorer then
        local sdk_lock = read_file(require_file(path(root, "sdk", "sdk-lock.json"), "SDK lock"))
        local plugin_bundle_id = sdk_lock:match('"bundle_id"%s*:%s*"([%w%-]+)"')
        if not plugin_bundle_id then error("sdk-lock.json 缺少有效 bundle_id", 0) end
        plugin_specs = {
            { define = "PLUGIN_FOLDER_SIZE", root = "rust-folder-size-visual-column", dll = "rust_folder_size_visual_column.dll" },
            { define = "PLUGIN_SIZE_MAP", root = "rust-folder-size-map-view", dll = "rust_folder_size_map_view.dll" },
            { define = "PLUGIN_RUST_TOKEI", root = "rust-tokei-code-lines-column", dll = "rust_tokei_code_lines_column.dll" },
            { define = "PLUGIN_LUA_TOKEI", root = "lua-tokei-code-lines-column", dll = "lua_tokei_code_lines_column.dll" },
            { define = "PLUGIN_LOCK_OWNER", root = "rust-lock-owner-column", dll = "rust_lock_owner_column.dll" },
            { define = "PLUGIN_EXIF_RENAME", root = "rust-exif-rename-command", dll = "rust_exif_rename_command.dll" },
            { define = "PLUGIN_7Z", root = "rust-7z-virtual-folder", dll = "rust_7z_virtual_folder.dll" },
            { define = "PLUGIN_BULK_FOLDER", root = "lua-bulk-folder-generator", dll = "lua_bulk_folder_generator.dll" },
        }
        for _, plugin in ipairs(plugin_specs) do
            plugin.root_path = path(root, "sdk", "fixtures", plugin.root)
            plugin.manifest = require_file(path(plugin.root_path, "plugin-project.json"), plugin.root .. " project manifest")
            plugin.path = newest_sepack(path(plugin.root_path, "dist"), plugin_bundle_id)
            if not plugin.path then
                error(plugin.root .. " 缺少目前 SDK bundle " .. plugin_bundle_id .. " 的 .sepack 套件", 0)
            end
        end
        superexplorer_inputs = {
            APP_EXE = path(root, "target", "release", "SuperExplorer.exe"),
            BROKER_EXE = path(root, "target", "release", "explorer-extension-broker.exe"),
            MFT_HELPER_EXE = path(root, "target", "release", "superexplorer-mft-helper.exe"),
            MFT_SERVICE_EXE = path(root, "target", "release", "superexplorer-mft-service.exe"),
            SHELL_REVEAL_EXE = path(root, "target", "release", "superexplorer-shell-reveal.exe"),
            INDEXED_SEARCH_EXE = path(root, "target", "release", "superexplorer-indexed-search.exe"),
            WORKER_EXE = path(root, "target", "release", "explorer-extension-worker.exe"),
            QUIESCE_EXE = path(root, "target", "release", "superexplorer-quiesce.exe"),
            EVERYTHING_DLL = path(root, "target", "release", "Everything64.dll"),
        }
    end

    local superdesktop_inputs = {}
    local superdesktop_identity_inputs = {}
    if options.include_superdesktop then
        local release = path(superdesktop_root, "target", "release")
        superdesktop_inputs = {
            SD_APP_EXE = path(release, "superdesktop-app.exe"),
            SD_GUARDIAN_EXE = path(release, "superdesktop-guardian.exe"),
            SD_INSTALLER_EXE = path(release, "shell-installer.exe"),
            SD_PROVIDER_EXE = path(release, "shell-provider-host.exe"),
            SD_NOTIFICATION_EXE = path(release, "notification-area-host.exe"),
            SD_STATUS_EXE = path(release, "system-status-host.exe"),
            SD_TASKBAR_STATE_EXE = path(release, "taskbar-state-host.exe"),
            SD_TASKBAR_BAND_HOOK_DLL = path(release, "taskbar_band_hook.dll"),
        }
        if options.component == "superdesktop" then
            superdesktop_inputs.SD_INDEXED_SEARCH_EXE = path(root, "target", "release", "superexplorer-indexed-search.exe")
        end
        local identity = path(superdesktop_root, "build", "windows-identity")
        superdesktop_identity_inputs = {
            SD_IDENTITY_MSIX = path(identity, "SuperDesktop.WindowsShell.msix"),
            SD_IDENTITY_CER = path(identity, "SuperDesktop.WindowsShell.cer"),
            SD_IDENTITY_REGISTER_PS1 = path(superdesktop_root, "scripts", "register-windows-identity-package.ps1"),
        }
    end

    local dist = path(root, "dist")
    local output_stem = options.component == "all" and "SuperExplorer-Setup-"
        or options.component == "superexplorer" and "SuperExplorer-Test-Setup-"
        or "SuperDesktop-Test-Setup-"
    local output = path(dist, output_stem .. version .. "-x64.exe")
    local temporary_name = assert(os.tmpname():match("[^\\/]+$"))
    local temporary_output = path(dist, "." .. temporary_name .. "-" .. output_stem .. "temporary.exe")

    if makensis then
        print("NSIS 執行環境：" .. makensis)
    else
        print("測試安裝程式改用 first-party SuperExplorer setup（非 NSIS）")
    end

    if options.check then
        print("[完成] " .. options.component .. " 安裝程式工具、layout 與 admission 皆可使用")
        return 0
    end

    fs.mkdir_p(dist)

    if not options.skip_build then
        if options.include_superexplorer then
            finalize_superexplorer.run(root, "release", logs)
        elseif options.component == "superdesktop" then
            process.run({
                stage = "建置獨立 SuperDesktop 的索引查詢程式",
                exe = "cargo.exe",
                args = { "build", "-p", "explorer-app", "--bin", "superexplorer-indexed-search",
                    "--release", "--locked", "--offline" },
                cwd = root,
                log_path = path(logs, "installer-superdesktop-indexed-search.log"),
            })
        end
        if options.include_superdesktop then
            process.run({
                stage = "建置 SuperDesktop locked offline release workspace",
                exe = "cargo.exe",
                args = { "build", "--workspace", "--all-targets", "--release", "--locked", "--offline" },
                cwd = superdesktop_root,
                log_path = path(logs, "installer-superdesktop-release.log"),
            })
        end
    end
    if options.include_superdesktop then
        process.run({
            stage = "建置 SuperDesktop Windows notification identity package",
            exe = path(assert(os.getenv("SystemRoot")), "System32", "WindowsPowerShell", "v1.0", "powershell.exe"),
            args = {
                "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File",
                path(superdesktop_root, "scripts", "prepare-windows-identity-package.ps1"),
                "-OutputDirectory", path(superdesktop_root, "build", "windows-identity"),
            },
            cwd = superdesktop_root,
            log_path = path(logs, "installer-superdesktop-identity.log"),
        })
    end

    local selected_size = 0
    for define, file_path in pairs(superexplorer_inputs) do
        selected_size = selected_size + validate_executable(file_path, "SuperExplorer " .. define)
    end
    for _, plugin in ipairs(plugin_specs) do
        require_file(plugin.path, plugin.root .. " Plugin .sepack")
        selected_size = selected_size + assert(lfs.attributes(plugin.path, "size"))
    end
    for define, file_path in pairs(superdesktop_inputs) do
        selected_size = selected_size + validate_executable(file_path, "SuperDesktop " .. define)
    end
    for define, file_path in pairs(superdesktop_identity_inputs) do
        require_file(file_path, "SuperDesktop " .. define)
        selected_size = selected_size + assert(lfs.attributes(file_path, "size"))
    end

    os.remove(temporary_output)
    if options.component == "superexplorer" then
        process.run({
            stage = "建置 first-party SuperExplorer setup stub",
            exe = "cargo.exe",
            args = {
                "build", "-p", "explorer-setup", "--bin", "superexplorer-setup",
                "--release", "--locked", "--offline",
            },
            cwd = root,
            log_path = path(logs, "installer-superexplorer-setup-cargo.log"),
        })
        local stub = require_file(path(root, "target", "release", "superexplorer-setup.exe"), "SuperExplorer setup stub")
        local payload = path(logs, "superexplorer-setup-payload")
        fs.remove_tree(payload)
        fs.mkdir_p(path(payload, "plugins"))
        local staged = {
            { superexplorer_inputs.APP_EXE, "SuperExplorer.exe" },
            { superexplorer_inputs.BROKER_EXE, "explorer-extension-broker.exe" },
            { superexplorer_inputs.MFT_HELPER_EXE, "superexplorer-mft-helper.exe" },
            { superexplorer_inputs.MFT_SERVICE_EXE, "superexplorer-mft-service.exe" },
            { superexplorer_inputs.SHELL_REVEAL_EXE, "superexplorer-shell-reveal.exe" },
            { superexplorer_inputs.INDEXED_SEARCH_EXE, "superexplorer-indexed-search.exe" },
            { superexplorer_inputs.WORKER_EXE, "explorer-extension-worker.exe" },
            { superexplorer_inputs.QUIESCE_EXE, "superexplorer-quiesce.exe" },
            { superexplorer_inputs.EVERYTHING_DLL, "Everything64.dll" },
            { path(root, "scripts", "Collect-StartupDiagnostics.ps1"), "Collect-StartupDiagnostics.ps1" },
            { path(root, "scripts", "Collect-StartupDiagnostics.cmd"), "Collect-StartupDiagnostics.cmd" },
        }
        for _, item in ipairs(staged) do
            fs.copy_if_different(item[1], path(payload, item[2]))
        end
        for _, plugin in ipairs(plugin_specs) do
            fs.copy_if_different(plugin.path, path(payload, "plugins", plugin.root .. ".sepack"))
        end
        write_file(path(payload, "setup-version.txt"), version .. "\n")
        process.run({
            stage = "封裝 SuperExplorer 測試安裝程式",
            exe = stub,
            args = {
                "--create-installer",
                "--payload-dir",
                payload,
                "--output",
                temporary_output,
            },
            cwd = root,
            log_path = path(logs, "installer-superexplorer-setup-pack.log"),
        })
    else
        local define_lines = {}
        local function add_define(name, value)
            value = tostring(value)
            if value:find('["\r\n]') then error("NSIS define 含有不允許的字元：" .. name, 0) end
            define_lines[#define_lines + 1] = string.format('!define %s "%s"', name, value)
        end
        add_define("APP_VERSION", version)
        add_define("OUTPUT_FILE", temporary_output)
        add_define("OUTPUT_BASENAME", output_stem .. version .. "-x64.exe")
        if options.component == "all" then define_lines[#define_lines + 1] = "!define INCLUDE_SUPERDESKTOP 1" end
        for define, file_path in pairs(superexplorer_inputs) do add_define(define, file_path) end
        for _, plugin in ipairs(plugin_specs) do add_define(plugin.define, plugin.path) end
        for define, file_path in pairs(superdesktop_inputs) do add_define(define, file_path) end
        for define, file_path in pairs(superdesktop_identity_inputs) do add_define(define, file_path) end
        local defines_path = path(logs, "installer-defines-" .. options.component .. ".nsh")
        write_file(defines_path, table.concat(define_lines, "\r\n") .. "\r\n")
        process.run({
            stage = "編譯 NSIS 安裝程式",
            exe = makensis,
            args = {
                "/V4",
                "/WX",
                "/INPUTCHARSET",
                "UTF8",
                "/OUTPUTCHARSET",
                "UTF8",
                "/DGENERATED_DEFINES=" .. defines_path,
                nsis_script,
            },
            cwd = root,
            log_path = path(logs, "installer-nsis-" .. options.component .. ".log"),
        })
    end
    validate_executable(temporary_output, "暫存安裝程式")
    publish.apk(temporary_output, output)
    local installer_size = validate_executable(output, "安裝程式")

    if options.auto_install and not options.no_launch then
        local install_dir
        local queried, resolved = pcall(query_superexplorer_install_directory, logs)
        if queried and type(resolved) == "string" and not resolved:match("^%s*$") then
            install_dir = resolved
        else
            local program_files = os.getenv("ProgramW6432") or os.getenv("ProgramFiles")
            if not program_files or program_files:match("^%s*$") then
                error("無法解析 Program Files 目錄，無法在安裝前關閉 SuperExplorer", 0)
            end
            install_dir = path(program_files, "SuperExplorer")
            print("[資訊] 尚未讀到安裝目錄登錄，改對預設路徑關閉 SuperExplorer：" .. install_dir)
        end
        local quiesce_helper = path(root, "installer", "quiesce-superexplorer.ps1")
        require_file(quiesce_helper, "SuperExplorer quiesce helper")
        process.run({
            stage = "封裝完成後關閉已安裝的 SuperExplorer",
            exe = powershell_exe(),
            args = {
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                quiesce_helper,
                "-InstallDirectory",
                install_dir,
            },
            cwd = root,
            log_path = path(logs, "installer-superexplorer-pre-install-quiesce.log"),
        })
        local silent_helper = path(root, "installer", "silent-install-elevated.ps1")
        require_file(silent_helper, "SuperExplorer elevated silent install helper")
        local ok, failure = pcall(function()
            process.run({
                stage = "同步安裝 SuperExplorer 測試版本",
                exe = powershell_exe(),
                args = {
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    silent_helper,
                    "-InstallerPath",
                    output,
                },
                cwd = dist,
                log_path = path(logs, "installer-superexplorer-silent-install.log"),
            })
            local installed_executable = verify_installed_superexplorer(superexplorer_inputs, logs)
            start_verified_superexplorer(installed_executable, logs)
        end)
        if not ok then
            print("[警告] 安裝或驗證失敗，嘗試重新啟動目前已安裝的 SuperExplorer")
            pcall(start_verified_superexplorer, path(install_dir, "SuperExplorer.exe"), logs)
            error(failure, 0)
        end
    elseif not options.no_launch then
        process.start({
            stage = "啟動安裝程式",
            exe = output,
            cwd = dist,
        })
    end

    print(string.format("[完成] 模式：%s，選取輸入合計 %d 位元組", options.component, selected_size))
    print(string.format("[完成] 安裝程式：%s（%d 位元組）", output, installer_size))
    if options.no_launch then
        print("[完成] 已略過啟動安裝程式")
    elseif options.auto_install then
        print("[完成] 已同步安裝、驗證並啟動本次SuperExplorer測試版本")
    else
        print("[完成] 已啟動本次建置的 " .. options.component .. " 安裝程式")
    end
    return 0
end

local function format_failure(failure)
    if type(failure) ~= "table" then return "[錯誤] " .. tostring(failure) end
    local lines = {
        "[錯誤] 子程序執行失敗",
        "階段：" .. tostring(failure.stage or "未知"),
        "命令：" .. tostring(failure.command or "未知"),
        "工作目錄：" .. tostring(failure.cwd or "未知"),
        "結束代碼：" .. tostring(failure.exit_code or "未知"),
        "記錄檔：" .. tostring(failure.log_path or "未知"),
    }
    if failure.tail and failure.tail ~= "" then
        lines[#lines + 1] = "輸出末尾："
        lines[#lines + 1] = failure.tail
    end
    return table.concat(lines, "\n")
end

local function run_main()
    local ok, result = pcall(main)
    if ok then return type(result) == "number" and result or 0 end
    io.stderr:write(format_failure(result) .. "\n")
    return type(result) == "table" and tonumber(result.exit_code) or 1
end

os.exit(run_main())
