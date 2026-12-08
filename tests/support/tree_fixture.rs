//! fixtures write their configuration in the short legacy file layout; `convert` turns it into the
//! tree the engine reads, in place, by running the tree converter over it. Converted sources move
//! to `.legacy`, and a later call converts them again with whatever was added since. Machine-local
//! settings land in the `settings.json` beside a `config` folder.

use std::path::Path;

fn restore(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            restore(&entry.path(), &target);
        } else if !target.exists() {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

const LEGACY: [&str; 14] = [
    "engine.yaml",
    "engine.yml",
    "engine.d",
    "runners",
    "providers",
    "permissions",
    "profiles",
    "workflows",
    "hooks.yaml",
    "hooks.d",
    "config.yaml",
    "defaults.yaml",
    "teams",
    "services",
];

/// converts a state-home config folder only when it holds legacy files, so every fixture that
/// writes the short layout reads as a tree without naming the converter.
pub fn convert_if_legacy(config: &Path) {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    if LEGACY.iter().any(|name| config.join(name).exists()) {
        convert(config);
    }
}

fn merge(into: &mut serde_json::Value, from: serde_json::Value) {
    match (into, from) {
        (serde_json::Value::Object(into), serde_json::Value::Object(from)) => {
            for (key, value) in from {
                merge(into.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (into, from) => *into = from,
    }
}

/// the short name each shipped default model has, keyed by provider and id
fn shipped_model_names() -> std::collections::BTreeMap<(String, String), String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/models");
    let quoted = |text: &str, key: &str| {
        text.split(key)
            .nth(1)
            .and_then(|rest| rest.split('\'').next())
            .map(str::to_owned)
    };
    let mut names = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if let (Some(provider), Some(id), Some(short)) = (
            quoted(&text, "provider: '"),
            quoted(&text, "id: '"),
            path.file_stem().and_then(|stem| stem.to_str()),
        ) {
            names.insert((provider, id), short.to_string());
        }
    }
    names
}

pub fn convert(config: &Path) {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/team-machine");
    let legacy = config.join(".legacy");
    restore(&legacy, config);
    let out = config.with_extension("tree-fixture");
    let _ = std::fs::remove_dir_all(&out);
    let output = std::process::Command::new("bun")
        .arg("--no-env-file")
        .arg(package.join("src/migrate.ts"))
        .arg("config")
        .arg(config)
        .arg(&out)
        .current_dir(&package)
        .output()
        .expect("start the fixture converter");
    assert!(
        output.status.success(),
        "convert fixture config: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("converter report");
    let names = |key: &str| {
        report[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    for name in names("consumed") {
        let target = legacy.join(&name);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&target);
        let _ = std::fs::remove_file(&target);
        let source = config.join(name);
        if !source.exists() {
            continue;
        }
        std::fs::rename(&source, target).unwrap();
        // an emptied folder would still read as legacy
        for folder in source
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != config)
        {
            if std::fs::remove_dir(folder).is_err() {
                break;
            }
        }
    }
    // the converter names a model by its id; the shipped defaults name the same id by a short name, and two
    // names for one id is a duplicate option value
    let defaults = shipped_model_names();
    for written in names("written") {
        let field = |text: &str, key: &str| {
            text.split(&format!("\"{key}\": \""))
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .map(str::to_owned)
        };
        let name = written
            .strip_prefix("models/")
            .and_then(|_| {
                let text = std::fs::read_to_string(out.join(&written)).ok()?;
                defaults.get(&(field(&text, "provider")?, field(&text, "id")?))
            })
            .map_or(written.clone(), |short| format!("models/{short}.ts"));
        let target = config.join(&name);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::rename(out.join(&written), &target).unwrap();
        // a test rewriting a converted file moments later must still change its stamp
        std::fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
    }
    if report["local"]
        .as_object()
        .is_some_and(|local| !local.is_empty())
    {
        assert!(
            config.file_name().is_some_and(|name| name == "config"),
            "machine-local fixture settings need a `config` folder inside a state home"
        );
        let path = config.parent().unwrap().join("settings.json");
        let mut settings = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        merge(&mut settings, report["local"].clone());
        std::fs::write(path, settings.to_string()).unwrap();
    }
    let _ = std::fs::remove_dir_all(out);
}
