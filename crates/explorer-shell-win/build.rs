fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .file("src/seh_shell_execute.cpp")
        // /EHa lets the structured handler see C++ exceptions (0xE06D7363) that
        // Visual Studio's .sln association can throw back into this process.
        .flag("/EHa");
    if let Some(sdk) = latest_windows_sdk_include() {
        for sub in ["ucrt", "shared", "um"] {
            build.include(sdk.join(sub));
        }
    }
    if let Some(msvc) = latest_msvc_include() {
        build.include(msvc);
    }
    build.compile("seh_shell_execute");
    println!("cargo:rustc-link-lib=shell32");
    println!("cargo:rerun-if-changed=src/seh_shell_execute.cpp");
}

fn latest_windows_sdk_include() -> Option<std::path::PathBuf> {
    // Developer prompts export WindowsSdkDir; otherwise derive the Windows Kits
    // root from the machine's Program Files (x86) instead of assuming `C:`.
    let kits = env_path("WindowsSdkDir").or_else(|| {
        env_path("ProgramFiles(x86)")
            .or_else(|| env_path("ProgramFiles"))
            .map(|root| root.join("Windows Kits").join("10"))
    })?;
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    latest_child(&kits.join("Include"))
}

fn latest_msvc_include() -> Option<std::path::PathBuf> {
    println!("cargo:rerun-if-env-changed=VCToolsInstallDir");
    if let Some(tools) = env_path("VCToolsInstallDir") {
        let include = tools.join("include");
        if include.is_dir() {
            return Some(include);
        }
    }
    let installation = visual_studio_installation()?;
    let tools = latest_child(&installation.join("VC").join("Tools").join("MSVC"))?;
    Some(tools.join("include"))
}

/// Asks vswhere (shipped with every Visual Studio installer) for the newest
/// installation with the C++ toolset, whatever its version, edition, or drive.
fn visual_studio_installation() -> Option<std::path::PathBuf> {
    let installer_root = env_path("ProgramFiles(x86)").or_else(|| env_path("ProgramFiles"))?;
    let vswhere = installer_root
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    let output = std::process::Command::new(vswhere)
        .args([
            "-latest",
            "-prerelease",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .ok()?;
    let path = String::from_utf8(output.stdout).ok()?;
    let path = path.lines().next()?.trim();
    (!path.is_empty()).then(|| std::path::PathBuf::from(path))
}

fn env_path(variable: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
}

fn latest_child(root: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut children = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    children.sort();
    children.pop()
}
