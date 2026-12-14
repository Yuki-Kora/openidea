//! clangd fallback for Win64 Unreal Editor builds. Reuse UBT outputs without running a build.
use ide_language::LanguageServerConfig;
use serde::Deserialize;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    root_local_path: PathBuf,
    modules: Vec<Module>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Module {
    name: String,
    base_directory: PathBuf,
}

/// Called on the server launch worker, after user overrides have been applied.
pub fn configure(cfg: &mut LanguageServerConfig, root: &Path, cache: &Path) {
    if cfg.name != "clangd"
        || cfg.args.iter().any(|arg| arg.trim_start_matches('-').starts_with("compile-commands-dir"))
        || cfg
            .initialization_options
            .as_ref()
            .is_some_and(|opts| opts.get("compilationDatabasePath").is_some() || opts.get("fallbackFlags").is_some())
        || !root.join("Intermediate/Build/Win64").is_dir()
        || ["compile_commands.json", "build/compile_commands.json", "compile_flags.txt", ".clangd"]
            .iter()
            .any(|name| root.join(name).exists())
    {
        return;
    }
    if let Some(db) = database(root, cache) {
        if let Err(e) = ide_vfs::write_atomic(&cache.join("compile_commands.json"), &db) {
            tracing::warn!("Cannot cache Unreal compilation database: {e}");
            return;
        }
        cfg.args.push(format!("--compile-commands-dir={}", cache.display()));
    }
}

fn database(root: &Path, cache: &Path) -> Option<Vec<u8>> {
    let build = root.join("Intermediate/Build/Win64");
    let project = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "uproject"))?;
    let target = format!("{}Editor", project.file_stem()?.to_str()?);
    let manifest = build.join(&target).join(format!("{target}.uhtmanifest"));
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest).ok()?).ok()?;
    let engine = manifest.root_local_path.join("Engine/Source");
    if !engine.join("Runtime/Core/Public/CoreMinimal.h").is_file() {
        return None;
    }
    let mut commands = Vec::new();
    for module in manifest.modules {
        let name = module.name;
        if !module.base_directory.starts_with(root.join("Source"))
            || module.base_directory.components().any(|c| c == std::path::Component::ParentDir)
            || name.is_empty()
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let dir = build.join("x64/UnrealEditor/Development").join(&name);
        let definitions = dir.join(format!("Definitions.{name}.h"));
        let shared = dir.join(format!("{name}.Shared.rsp"));
        let Ok(raw) = fs::read_to_string(shared) else { continue };
        let Some(standard) = cpp_standard(&dir) else { continue };
        if !definitions.is_file() {
            continue;
        }
        let flags = clang_flags(&raw);
        if !flags.lines().any(|line| line.starts_with("/I")) {
            continue;
        }
        fs::create_dir_all(cache).ok()?;
        let response = cache.join(format!("{name}.rsp"));
        ide_vfs::write_atomic(&response, flags.as_bytes()).ok()?;
        // Unity build inputs are generated amalgamations. Give clangd the original
        // translation units so it can infer the right command for nearby headers.
        for entry in ignore::WalkBuilder::new(&module.base_directory)
            .standard_filters(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .build()
            .flatten()
        {
            let file = entry.path();
            if file.extension().is_some_and(|ext| ext == "cpp") && entry.file_type().is_some_and(|t| t.is_file()) {
                commands.push(json!({"file":file, "directory":engine, "arguments":[
                    "clang-cl", format!("@{}", response.display()), "/TP", standard,
                    format!("/FI{}", definitions.display()), file
                ]}));
            }
        }
    }
    if commands.is_empty() {
        return None;
    }
    serde_json::to_vec(&commands).ok()
}

fn cpp_standard(dir: &Path) -> Option<String> {
    fs::read_dir(dir).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".cpp.obj.rsp")).find_map(
        |entry| {
            let content = fs::read_to_string(entry.path()).ok()?;
            content.lines().find(|line| line.starts_with("/std:c++")).map(str::to_owned)
        },
    )
}

// Avoid MSVC-only PCH, warning, and output options. Only pass known semantic
// arguments, never arbitrary switches or nested response files from a project.
fn clang_flags(raw: &str) -> String {
    let mut flags = String::new();
    for line in raw.lines().map(str::trim) {
        if let Some((prefix, value)) = line
            .strip_prefix("/I ")
            .map(|s| ("/I", s))
            .or_else(|| line.strip_prefix("/external:I ").map(|s| ("/imsvc", s)))
        {
            let path = value.trim_matches('"');
            if path.is_empty() || path.contains('"') || path.ends_with('\\') {
                continue;
            }
            flags.push_str(&format!("{prefix}\"{path}\"\n"));
        } else if matches!(line, "/MD" | "/MDd" | "/EHsc" | "/permissive-" | "/Zc:__cplusplus" | "/Zc:preprocessor")
            || (line.starts_with("/D") && !line.contains([' ', '\t', '"']))
        {
            flags.push_str(line);
            flags.push('\n');
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clangd() -> LanguageServerConfig {
        let registry = ide_language::LanguageRegistry::load(None).unwrap();
        registry
            .get(&ide_core::LanguageId::new("cpp"))
            .unwrap()
            .language_servers
            .iter()
            .find(|s| s.name == "clangd")
            .unwrap()
            .clone()
    }

    #[test]
    fn unity_build_uses_module_flags_for_original_sources_and_preserves_explicit_databases() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Test Game");
        let cache = tmp.path().join("cache");
        let engine = tmp.path().join("UE");
        let build = root.join("Intermediate/Build/Win64");
        let source = root.join("Source/Game");
        let module = build.join("x64/UnrealEditor/Development/Game");
        let core = engine.join("Engine/Source/Runtime/Core/Public");
        for dir in [&core, &source.join("Private"), &module, &build.join("TestEditor")] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(core.join("CoreMinimal.h"), "").unwrap();
        fs::write(root.join("Test.uproject"), "{}").unwrap();
        fs::write(
            build.join("TestEditor/TestEditor.uhtmanifest"),
            json!({
                "RootLocalPath": engine, "Modules": [{"Name":"Game","BaseDirectory":source}]
            })
            .to_string(),
        )
        .unwrap();
        let cpp = source.join("Private/Panel.cpp");
        fs::write(&cpp, "").unwrap();
        fs::write(module.join("Definitions.Game.h"), "").unwrap();
        fs::write(
            module.join("Game.Shared.rsp"),
            "/I \"Runtime/Core/Public\"\r\n/external:I \"C:/SDK Headers\"\r\n/DGAME=1\r\n/WX\r\n/X\r\n",
        )
        .unwrap();
        fs::write(module.join("Module.Game.1.cpp.obj.rsp"), "/Yu\"pch.h\"\n/std:c++20\n/Fo\"output.obj\"").unwrap();
        let mut cfg = clangd();
        configure(&mut cfg, &root, &cache);
        assert!(cfg.args.contains(&format!("--compile-commands-dir={}", cache.display())));
        let db: Vec<serde_json::Value> =
            serde_json::from_slice(&fs::read(cache.join("compile_commands.json")).unwrap()).unwrap();
        assert_eq!(db.len(), 1);
        assert_eq!(Path::new(db[0]["file"].as_str().unwrap()), cpp);
        assert_eq!(Path::new(db[0]["directory"].as_str().unwrap()), engine.join("Engine/Source"));
        let args = db[0]["arguments"].as_array().unwrap();
        assert!(args.contains(&json!("/std:c++20")));
        let forced = args.iter().find_map(|arg| arg.as_str()?.strip_prefix("/FI")).unwrap();
        assert_eq!(Path::new(forced), module.join("Definitions.Game.h"));
        let flags = fs::read_to_string(args[1].as_str().unwrap().strip_prefix('@').unwrap()).unwrap();
        assert!(
            flags.contains("Runtime/Core/Public")
                && flags.contains("/imsvc\"C:/SDK Headers\"")
                && flags.contains("/DGAME=1")
        );
        assert!(!flags.contains("/WX") && !flags.contains("/X"));
        let mut explicit = clangd();
        explicit.args.push("--compile-commands-dir=other".into());
        let old = explicit.clone();
        configure(&mut explicit, &root, &cache);
        assert_eq!(explicit, old);
        fs::write(root.join("compile_commands.json"), "[]").unwrap();
        let mut cfg = clangd();
        configure(&mut cfg, &root, &cache);
        assert_eq!(cfg, clangd());
    }
}
