//! Build C# test assemblies once per source, project and compiler configuration.
//! Shared by the CIL conformance corpus, focused regressions and CLI tests.
#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use lumen_common::fasthash::{fnv1a64, FNV1A64_OFFSET};
use lumen_os::child::run_timeout;

const PROJECT: &str = include_str!("../corpus/Prog.csproj");
const TIMEOUT: Duration = Duration::from_secs(60);

fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test exe");
    exe.ancestors().nth(3).expect("target dir").to_path_buf()
}

fn framework(project: &str) -> &str {
    project.split_once("<TargetFramework>").and_then(|(_, rest)| {
        rest.split_once("</TargetFramework>").map(|(name, _)| name)
    }).expect("managed fixture target framework")
}

fn major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

fn required() -> bool {
    std::env::var("LUMEN_CIL_REQUIRE_SDK").as_deref() == Ok("1")
}

/// The corpus uses preview language features and the pinned target framework.
pub fn have_sdk() -> bool {
    let target = framework(PROJECT);
    let want = major(target.trim_start_matches("net")).expect("SDK version");
    let available = run_timeout(Command::new("dotnet").arg("--list-sdks"), TIMEOUT).is_ok_and(|out| {
        out.status.success() && String::from_utf8_lossy(&out.stdout)
            .lines().filter_map(major).any(|sdk| sdk >= want)
    });
    assert!(available || !required(), "CIL tests require a .NET SDK for {target}");
    available
}

pub fn build(cache: &str, src: &str) -> Option<PathBuf> {
    optional(cache, src, PROJECT)
}

/// CLI smoke tests can also exercise earlier installed SDKs.
pub fn build_for_installed_sdk(cache: &str, src: &str) -> Option<PathBuf> {
    static INSTALLED: OnceLock<Option<u32>> = OnceLock::new();
    let Some(major) = INSTALLED.get_or_init(|| {
        run_timeout(Command::new("dotnet").arg("--version"), TIMEOUT)
            .ok()
            .filter(|sdk| sdk.status.success())
            .and_then(|sdk| major(&String::from_utf8_lossy(&sdk.stdout)))
            .filter(|major| *major >= 8)
    }) else {
        assert!(!required(), "{cache} requires a .NET SDK, version 8 or later");
        eprintln!("skipping {cache}, .NET SDK unavailable");
        return None;
    };
    optional(cache, src, &PROJECT.replace(framework(PROJECT), &format!("net{major}.0")))
}

fn optional(cache: &str, src: &str, project: &str) -> Option<PathBuf> {
    match cached(cache, src, project) {
        Ok(dll) => Some(dll),
        Err(error) if required() => panic!("{cache}: {error}"),
        Err(error) => {
            eprintln!("skipping {cache}, {error}");
            None
        }
    }
}

pub fn corpus(src: &str) -> Result<PathBuf, String> {
    cached("cil-cs", src, PROJECT)
}

fn cached(cache: &str, src: &str, project: &str) -> Result<PathBuf, String> {
    let target = target_dir();
    let runtime_async = src.lines().next().is_some_and(|s| s.contains("features: runtime-async"));
    let source_key = fnv1a64(FNV1A64_OFFSET, format!("{src}\0{project}").as_bytes());
    // Retain the corpus key so existing builds are reused across profiles.
    let key = fnv1a64(source_key, format!("\0{runtime_async}{}", framework(project)).as_bytes());
    let dir = target.join("cil-cs").join(format!("{key:016x}"));
    let dll = dir.join("out/app.dll");
    if dll.is_file() {
        return Ok(dll);
    }
    // Older focused tests gave each suite its own directory. Those builds
    // never selected the alternate async compiler feature.
    if !runtime_async && cache != "cil-cs" {
        let old = target.join(cache).join(format!("{source_key:016x}/out/app.dll"));
        if old.is_file() {
            return Ok(old);
        }
    }
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).map_err(|e| e.to_string())?;
    let file = proj.join("Program.cs");
    std::fs::write(&file, src).map_err(|e| e.to_string())?;
    std::fs::write(proj.join("app.csproj"), project).map_err(|e| e.to_string())?;
    let mut cmd = Command::new("dotnet");
    cmd.args(["build", "-c", "Release", "-o"])
        .arg(dir.join("out"))
        .args(["--nologo", "-v:q", "-m:2", "-p:NuGetAudit=false"])
        .arg(format!("-p:Src={}", file.display()))
        .current_dir(&proj);
    if runtime_async {
        cmd.args(["-p:Features=runtime-async=on", "-p:EnablePreviewFeatures=true"]);
    }
    let out = run_timeout(&mut cmd, TIMEOUT).map_err(|error| format!("dotnet build in {}: {error}", proj.display()))?;
    if out.status.success() && dll.is_file() {
        return Ok(dll);
    }
    Err(format!(
        "dotnet build in {} failed\n{}{}",
        proj.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}
