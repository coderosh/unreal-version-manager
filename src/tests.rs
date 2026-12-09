use crate::{engine, jobs, project, registry};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use zip::write::SimpleFileOptions;

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("uvm-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Builds a fake engine zip wrapped in a top-level folder, like Epic's downloads.
fn fake_zip(path: &PathBuf) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let exe = SimpleFileOptions::default().unix_permissions(0o755);
    let normal = SimpleFileOptions::default().unix_permissions(0o644);
    z.add_directory("Linux_Unreal_Engine_5.9.0_preview-1/Engine/", normal).unwrap();
    z.start_file("Linux_Unreal_Engine_5.9.0_preview-1/Engine/Build/Build.version", normal).unwrap();
    z.write_all(br#"{"MajorVersion":5,"MinorVersion":9,"PatchVersion":0,"BranchName":"++UE5+Release-5.9"}"#).unwrap();
    z.start_file("Linux_Unreal_Engine_5.9.0_preview-1/Engine/Binaries/Linux/UnrealEditor", exe).unwrap();
    z.write_all(b"#!/bin/sh\necho editor \"$@\"\n").unwrap();
    z.start_file("Linux_Unreal_Engine_5.9.0_preview-1/Engine/Binaries/Linux/libfoo.so.1", normal).unwrap();
    z.write_all(&vec![7u8; 3_000_000]).unwrap();
    z.add_symlink("Linux_Unreal_Engine_5.9.0_preview-1/Engine/Binaries/Linux/libfoo.so", "libfoo.so.1", normal).unwrap();
    z.finish().unwrap();
}

#[test]
fn install_scan_register_and_associate() {
    let base = tmpdir("all");
    std::env::set_var("XDG_CONFIG_HOME", base.join("config"));

    // Install from zip
    let zip = base.join("Linux_Unreal_Engine_5.9.0_preview-1.zip");
    fake_zip(&zip);
    assert_eq!(jobs::folder_name_for_zip(&zip), "5.9.0_preview-1");
    let root = base.join("engines");
    let ctx = eframe::egui::Context::default();
    let job = jobs::spawn_install(zip, root.clone(), false, ctx);
    for _ in 0..200 {
        if job.lock().unwrap().done { break }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let j = job.lock().unwrap();
    assert!(j.done && j.error.is_none(), "install failed: {:?}", j.error);
    drop(j);

    let dest = root.join("5.9.0_preview-1");
    let editor = dest.join("Engine/Binaries/Linux/UnrealEditor");
    assert!(std::fs::metadata(&editor).unwrap().permissions().mode() & 0o111 != 0, "editor not executable");
    assert!(std::fs::symlink_metadata(dest.join("Engine/Binaries/Linux/libfoo.so")).unwrap().file_type().is_symlink());
    assert!(!root.join(".partial-5.9.0_preview-1").exists());

    // Scan
    let engines = engine::scan(&root, &[]);
    assert_eq!(engines.len(), 1);
    assert_eq!(engines[0].version, "5.9.0");
    assert_eq!(engines[0].major_minor(), "5.9");
    assert!(engines[0].editor_exists());

    // Register (idempotent) and keep other ini sections
    let ini = base.join("config/Epic/UnrealEngine/Install.ini");
    std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
    std::fs::write(&ini, "[Other]\nfoo=bar\n").unwrap();
    let g1 = registry::register(&dest).unwrap();
    let g2 = registry::register(&dest).unwrap();
    assert_eq!(g1, g2);
    assert!(g1.starts_with('{') && g1.ends_with('}'));
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("[Other]\nfoo=bar") && text.contains(&format!("{g1}={}", dest.display())), "{text}");

    // Project association round trip
    let proj = base.join("MyGame/MyGame.uproject");
    std::fs::create_dir_all(proj.parent().unwrap()).unwrap();
    std::fs::write(&proj, "{\n\t\"FileVersion\": 3,\n\t\"EngineAssociation\": \"5.4\",\n\t\"Category\": \"\"\n}\n").unwrap();
    let regs = registry::installations();
    let p = project::load(&proj);
    assert_eq!(project::resolve(&p.association, &engines, &regs), None);
    project::set_association(&proj, &g1).unwrap();
    let p = project::load(&proj);
    assert_eq!(project::resolve(&p.association, &engines, &regs), Some(0));
    let text = std::fs::read_to_string(&proj).unwrap();
    assert!(text.find("FileVersion").unwrap() < text.find("Category").unwrap(), "key order lost");
    assert!(text.contains("\t\"FileVersion\""), "tab indent lost");

    let mut found = Vec::new();
    project::find_projects(&base, 3, &mut found);
    assert_eq!(found, vec![proj]);

    registry::unregister(&dest).unwrap();
    assert!(registry::installations().is_empty());

    // Installing again into an existing folder must fail cleanly
    let zip2 = base.join("Linux_Unreal_Engine_5.9.0_preview-1.zip");
    let job = jobs::spawn_install(zip2, root.clone(), false, eframe::egui::Context::default());
    for _ in 0..100 {
        if job.lock().unwrap().done { break }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(job.lock().unwrap().error.as_deref().unwrap_or("").contains("already exists"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn download_watcher_waits_for_finished_zip() {
    let base = tmpdir("watch");
    let dl = base.join("Downloads");
    let root = base.join("engines");
    std::fs::create_dir_all(&dl).unwrap();
    let zip = dl.join("Linux_Unreal_Engine_5.8.1.zip");
    std::fs::write(&zip, b"abc").unwrap();
    std::fs::write(dl.join("Linux_Unreal_Engine_5.8.1.zip.part"), b"").unwrap();
    std::fs::write(dl.join("something_else.zip"), b"abc").unwrap();
    // still downloading (.part present)
    assert!(jobs::finished_downloads(&dl, &root).is_empty());
    // finished
    std::fs::remove_file(dl.join("Linux_Unreal_Engine_5.8.1.zip.part")).unwrap();
    let ready = jobs::finished_downloads(&dl, &root);
    assert_eq!(ready, vec![(zip.clone(), 3)]);
    // already installed -> not offered
    std::fs::create_dir_all(root.join("5.8.1")).unwrap();
    assert!(jobs::finished_downloads(&dl, &root).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

fn cfg(x11: bool, gb: u32, tooltips_off: bool, mango_off: bool) -> crate::config::Config {
    crate::config::Config {
        use_x11: x11,
        shader_cache_gb: gb,
        disable_tooltips: tooltips_off,
        disable_mangohud: mango_off,
        ..Default::default()
    }
}

#[test]
fn editor_env_shader_cache() {
    let dir = PathBuf::from("/tmp/uvm-cache");
    let env = engine::editor_env(&cfg(false, 10, false, false), &dir);
    let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    assert_eq!(get("__GL_SHADER_DISK_CACHE_PATH").as_deref(), Some("/tmp/uvm-cache"));
    assert_eq!(get("__GL_SHADER_DISK_CACHE_SIZE").as_deref(), Some("10737418240"));
    assert_eq!(get("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP").as_deref(), Some("1"));
    assert_eq!(get("SDL_VIDEODRIVER"), None);
    assert_eq!(get("DISABLE_MANGOHUD"), None);

    // Everything off but x11.
    let env = engine::editor_env(&cfg(true, 0, false, false), &dir);
    assert_eq!(env, vec![("SDL_VIDEODRIVER".to_string(), "x11".to_string())]);
}

#[test]
fn tooltips_and_mangohud_options() {
    let dir = PathBuf::from("/tmp/uvm-cache");
    let on = cfg(false, 0, true, true);
    let env = engine::editor_env(&on, &dir);
    assert!(env.contains(&("DISABLE_MANGOHUD".to_string(), "1".to_string())));
    assert!(env.contains(&("MANGOHUD".to_string(), "0".to_string())));
    assert_eq!(engine::editor_args(&on), vec!["-ini:Engine:[SystemSettings]:Slate.EnableTooltips=0".to_string()]);
    assert!(engine::editor_args(&cfg(false, 0, false, true)).is_empty());
}

#[test]
fn old_config_gets_default_shader_cache() {
    let cfg: crate::config::Config = serde_json::from_str(r#"{"use_x11":false}"#).unwrap();
    assert_eq!(cfg.shader_cache_gb, 10);
    assert!(cfg.disable_tooltips && cfg.disable_mangohud);
    assert!(!cfg.use_x11);
}

#[test]
fn launch_passes_shader_cache_env() {
    let root = tmpdir("launch-env");
    let bin = root.join("Engine/Binaries/Linux");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(root.join("Engine/Build")).unwrap();
    std::fs::write(root.join("Engine/Build/Build.version"), br#"{"MajorVersion":5,"MinorVersion":9,"PatchVersion":0}"#).unwrap();
    let out = root.join("env.txt");
    let script = format!("#!/bin/sh\n{{ env; echo \"ARGS=$*\"; }} > '{}.tmp' && mv '{0}.tmp' '{0}'\n", out.display());
    std::fs::write(bin.join("UnrealEditor"), script).unwrap();
    std::fs::set_permissions(bin.join("UnrealEditor"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let e = engine::Engine::from_dir(&root, false).unwrap();
    engine::launch(&e, None, &cfg(false, 3, true, true)).unwrap();
    for _ in 0..50 {
        if out.exists() { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let env = std::fs::read_to_string(&out).unwrap();
    assert!(env.contains("__GL_SHADER_DISK_CACHE_SIZE=3221225472"));
    assert!(env.contains("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1"));
    assert!(env.contains(&format!("__GL_SHADER_DISK_CACHE_PATH={}", engine::shader_cache_dir().display())));
    assert!(env.contains("DISABLE_MANGOHUD=1"));
    assert!(env.contains("ARGS=-ini:Engine:[SystemSettings]:Slate.EnableTooltips=0"));
    assert!(engine::shader_cache_dir().is_dir());
    let _ = std::fs::remove_dir_all(&root);
}
