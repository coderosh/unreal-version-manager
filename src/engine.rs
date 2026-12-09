use crate::config::Config;
use serde::Deserialize;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Engine {
    /// Folder that contains `Engine/`.
    pub root: PathBuf,
    /// "5.9.0"
    pub version: String,
    pub branch: String,
    pub editor: PathBuf,
    /// Added by hand (outside the engines folder).
    pub manual: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BuildVersion {
    major_version: u32,
    minor_version: u32,
    patch_version: u32,
    #[serde(default)]
    branch_name: String,
}

impl Engine {
    /// Reads `Engine/Build/Build.version` in `dir`.
    pub fn from_dir(dir: &Path, manual: bool) -> Option<Engine> {
        let text = std::fs::read_to_string(dir.join("Engine/Build/Build.version")).ok()?;
        let v: BuildVersion = serde_json::from_str(&text).ok()?;
        Some(Engine {
            root: dir.to_path_buf(),
            version: format!("{}.{}.{}", v.major_version, v.minor_version, v.patch_version),
            branch: v.branch_name,
            editor: dir.join("Engine/Binaries/Linux/UnrealEditor"),
            manual,
        })
    }

    /// Looks in `dir` itself, then one level down (zips often wrap everything in a folder).
    pub fn find_in(dir: &Path, manual: bool) -> Option<Engine> {
        if let Some(e) = Engine::from_dir(dir, manual) {
            return Some(e);
        }
        let mut found = None;
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(e) = Engine::from_dir(&p, manual) {
                    found = Some(e);
                    break;
                }
            }
        }
        found
    }

    pub fn folder_name(&self) -> String {
        self.root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub fn major_minor(&self) -> String {
        self.version.split('.').take(2).collect::<Vec<_>>().join(".")
    }

    pub fn editor_exists(&self) -> bool {
        self.editor.is_file()
    }

    fn version_key(&self) -> Vec<u32> {
        self.version.split('.').filter_map(|p| p.parse().ok()).collect()
    }
}

/// Newest first; ties broken by folder name.
fn newest_first(a: &Engine, b: &Engine) -> Ordering {
    b.version_key()
        .cmp(&a.version_key())
        .then_with(|| b.folder_name().cmp(&a.folder_name()))
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let ca = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let cb = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

pub fn scan(root: &Path, extra: &[PathBuf]) -> Vec<Engine> {
    let mut out: Vec<Engine> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for entry in rd.flatten() {
            let p = entry.path();
            let hidden = p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if p.is_dir() && !hidden {
                if let Some(e) = Engine::find_in(&p, false) {
                    out.push(e);
                }
            }
        }
    }
    for p in extra {
        if let Some(e) = Engine::find_in(p, true) {
            if !out.iter().any(|o| same_path(&o.root, &e.root)) {
                out.push(e);
            }
        }
    }
    out.sort_by(newest_first);
    out
}

/// Starts a program detached from this app and reaps it in the background.
pub fn spawn_detached(
    program: &Path,
    args: &[&Path],
    cwd: Option<&Path>,
    envs: &[(&str, &str)],
) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .envs(envs.iter().copied());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The editor's own NVIDIA shader cache folder, kept apart from the shared
/// ~/.cache/nvidia/GLCache so other apps can't push Unreal's shaders out of it.
pub fn shader_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("unreal-version-manager")
        .join("nvidia-shader-cache")
}

/// Environment the editor is started with. `shader_cache_gb` = 0 leaves the
/// NVIDIA driver's defaults alone.
pub fn editor_env(cfg: &Config, cache_dir: &Path) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if cfg.use_x11 {
        env.push(("SDL_VIDEODRIVER".into(), "x11".into()));
    }
    if cfg.shader_cache_gb > 0 {
        let bytes = u64::from(cfg.shader_cache_gb) * 1024 * 1024 * 1024;
        env.push(("__GL_SHADER_DISK_CACHE".into(), "1".into()));
        env.push(("__GL_SHADER_DISK_CACHE_PATH".into(), cache_dir.display().to_string()));
        env.push(("__GL_SHADER_DISK_CACHE_SIZE".into(), bytes.to_string()));
        // Without this the driver still trims the cache back to its built-in limit.
        env.push(("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP".into(), "1".into()));
    }
    if cfg.disable_mangohud {
        // MangoHud's Vulkan layer turns on with MANGOHUD=1 and has DISABLE_MANGOHUD=1
        // as its off switch; set both so a system-wide MANGOHUD=1 doesn't reach the editor.
        env.push(("MANGOHUD".into(), "0".into()));
        env.push(("DISABLE_MANGOHUD".into(), "1".into()));
    }
    env
}

/// Extra editor command-line arguments, after the project path.
pub fn editor_args(cfg: &Config) -> Vec<String> {
    let mut args = Vec::new();
    if cfg.disable_tooltips {
        args.push("-ini:Engine:[SystemSettings]:Slate.EnableTooltips=0".into());
    }
    args
}

pub fn launch(engine: &Engine, project: Option<&Path>, cfg: &Config) -> std::io::Result<()> {
    let extra = editor_args(cfg);
    let mut args: Vec<&Path> = project.into_iter().collect();
    args.extend(extra.iter().map(Path::new));
    let dir = shader_cache_dir();
    if cfg.shader_cache_gb > 0 {
        std::fs::create_dir_all(&dir)?;
    }
    let env = editor_env(cfg, &dir);
    let envs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    spawn_detached(&engine.editor, &args, engine.editor.parent(), &envs)
}

/// Bytes used by the files directly in `dir` (the NVIDIA cache is flat, plus one level).
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Opens a URL in the default browser.
pub fn open_url(url: &str) -> std::io::Result<()> {
    spawn_detached(Path::new("xdg-open"), &[Path::new(url)], None, &[])
}

pub fn open_folder(path: &Path) -> std::io::Result<()> {
    spawn_detached(Path::new("xdg-open"), &[path], None, &[])
}
