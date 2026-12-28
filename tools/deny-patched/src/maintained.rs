//! Maintenance provenance for VM Remote Console's exact in-house D-Bus snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{array, field, str_field};

const FORGE_REVISION: &str = "4aa7ca994901a1681258b72f49798ec976a15101";

struct Snapshot {
    name: &'static str,
    version: &'static str,
    path: &'static str,
    digest: &'static str,
}

const SNAPSHOTS: &[Snapshot] = &[
    Snapshot {
        name: "atspi",
        version: "0.30.0",
        path: "patches/atspi-0.30.0",
        digest: "cc7b4e8b3722878baeaacb79f412288b170064f58717dfe64f860ed018a56e1a",
    },
    Snapshot {
        name: "atspi-common",
        version: "0.14.0",
        path: "patches/atspi-common-0.14.0",
        digest: "8c0f4d1c7732d9753c2d698b62d6efbb80bb8042a5cbca97dd94e9d464ab2941",
    },
    Snapshot {
        name: "atspi-proxies",
        version: "0.14.0",
        path: "patches/atspi-proxies-0.14.0",
        digest: "bdee1d6bbd7aac2bdd81777924928a777fc29a05757b6590253fe02cfc3311ef",
    },
    Snapshot {
        name: "accesskit_atspi_common",
        version: "0.21.2",
        path: "patches/accesskit_atspi_common-0.21.2",
        digest: "34f0eb4a7dcdbe86fa3cb07792db01b80e5b11e92660fc1a93dbea2d12c3c8c6",
    },
    Snapshot {
        name: "accesskit_unix",
        version: "0.24.2",
        path: "patches/accesskit_unix-0.24.2",
        digest: "2b9f4d014f41c57a0728d4f96e8fc67235c64408a1f61709cefeb912b2e2042a",
    },
];

fn files(dir: &Path, prefix: &str, found: &mut BTreeMap<String, PathBuf>) -> std::io::Result<()> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name().into_string().map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "non-UTF-8 snapshot path")
        })?;
        let path = item.path();
        let key = format!("{prefix}{name}");
        let kind = item.file_type()?;
        if kind.is_dir() {
            files(&path, &format!("{key}/"), found)?;
        } else if kind.is_file() {
            found.insert(key, path);
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("snapshot entry {key} is not a regular file"),
            ));
        }
    }
    Ok(())
}

/// Hash the sorted UTF-8 relative paths and exact file bytes, independent of checkout location.
fn fingerprint(dir: &Path) -> std::io::Result<String> {
    let mut found = BTreeMap::new();
    files(dir, "", &mut found)?;
    let mut hash = Sha256::new();
    for (name, path) in found {
        let bytes = fs::read(path)?;
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    Ok(hex::encode(hash.finalize()))
}

/// Only the packages Cargo resolved as these exact local sources qualify as in-house.
pub(crate) fn verified(metadata: &Value, project: &Path) -> Result<BTreeSet<String>, String> {
    let root = project
        .canonicalize()
        .map_err(|e| format!("resolve the audit project: {e}"))?;
    let mut verified = BTreeSet::new();
    for package in array(metadata, "packages") {
        let Some(snapshot) = SNAPSHOTS.iter().find(|s| {
            s.name == str_field(package, "name") && s.version == str_field(package, "version")
        }) else {
            continue;
        };
        if !field(package, "source").is_null() {
            continue;
        }
        let dir = project.join(snapshot.path);
        if Path::new(str_field(package, "manifest_path")) != dir.join("Cargo.toml") {
            continue;
        }
        if dir
            .canonicalize()
            .map_err(|e| format!("verify {} source path: {e}", snapshot.name))?
            != root.join(snapshot.path)
        {
            return Err(format!(
                "{} maintained snapshot path contains a link",
                snapshot.name
            ));
        }
        let actual =
            fingerprint(&dir).map_err(|e| format!("verify {} source bytes: {e}", snapshot.name))?;
        if actual != snapshot.digest {
            return Err(format!(
                "{} {} differs from the reviewed in-house snapshot at {FORGE_REVISION}",
                snapshot.name, snapshot.version,
            ));
        }
        verified.insert(str_field(package, "id").to_owned());
        println!(
            "deny-patched: {} {} verified against in-house Forge revision {FORGE_REVISION}",
            snapshot.name, snapshot.version
        );
    }
    Ok(verified)
}

/// Second pass keeps the actual source identity only for the verified in-house packages.
pub(crate) fn use_actual_sources(metadata: &mut Value, verified: &BTreeSet<String>) {
    for package in metadata["packages"].as_array_mut().into_iter().flatten() {
        if verified.contains(str_field(package, "id")) {
            package["source"] = Value::Null;
        }
    }
}

/// The release-identity pass assesses inherited defects and yanks. Its companion checks
/// unmaintained status under the original rule, on the graph with verified actual sources.
pub(crate) fn release_policy(path: &Path) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut config: toml::Table =
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    let advisories = config
        .get_mut("advisories")
        .and_then(toml::Value::as_table_mut)
        .ok_or("maintained dependency checks need [advisories] unmaintained = \"all\"")?;
    if advisories.get("unmaintained").and_then(toml::Value::as_str) != Some("all") {
        return Err("maintained dependency checks need [advisories] unmaintained = \"all\"".into());
    }
    advisories.insert("unmaintained".into(), toml::Value::String("none".into()));
    toml::to_string(&config).map_err(|e| format!("write release advisory policy: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_release_policy_preserves_yanks_and_every_other_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deny.toml");
        let policy = r#"
[advisories]
unmaintained = "all"
yanked = "deny"
unsound = "all"
db-path = "/example/advisories"
[graph]
targets = ["x86_64-unknown-linux-gnu"]
"#;
        fs::write(&path, policy).unwrap();
        let mut actual: toml::Table = toml::from_str(&release_policy(&path).unwrap()).unwrap();
        let advisories = actual["advisories"].as_table_mut().unwrap();
        assert_eq!(
            advisories.insert("unmaintained".into(), toml::Value::String("all".into())),
            Some(toml::Value::String("none".into()))
        );
        assert_eq!(actual, toml::from_str::<toml::Table>(policy).unwrap());
        fs::write(
            &path,
            policy.replace("unmaintained = \"all\"", "unmaintained = \"workspace\""),
        )
        .unwrap();
        assert!(release_policy(&path).is_err());
    }

    #[test]
    fn mutations_of_the_local_snapshot_fail_provenance_verification() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join(SNAPSHOTS[0].path);
        fs::create_dir_all(&source).unwrap();
        let manifest = source.join("Cargo.toml");
        fs::write(
            &manifest,
            format!(
                "[package]\nname = \"{}\"\nversion = \"{}\"\n",
                SNAPSHOTS[0].name, SNAPSHOTS[0].version
            ),
        )
        .unwrap();
        let mut graph = json!({"packages": [{
            "id": "a", "name": SNAPSHOTS[0].name, "version": SNAPSHOTS[0].version,
            "source": super::super::CRATES_IO,
            "manifest_path": manifest,
        }]});
        assert!(
            verified(&graph, dir.path()).unwrap().is_empty(),
            "a registry copy keeps its identity"
        );
        graph["packages"][0]["source"] = Value::Null;
        assert!(verified(&graph, dir.path())
            .unwrap_err()
            .contains("differs"));
    }

    #[test]
    fn maintenance_keeps_registry_namesakes_and_other_patches_as_published() {
        let identity = super::super::CRATES_IO;
        let mut graph = json!({"packages": [
            {"id": "local-atspi", "name": "atspi", "source": identity},
            {"id": "registry-atspi", "name": "atspi", "source": identity},
            {"id": "other-patch", "name": "unrelated", "source": identity}
        ]});
        use_actual_sources(&mut graph, &BTreeSet::from(["local-atspi".into()]));
        assert!(graph["packages"][0]["source"].is_null());
        assert_eq!(graph["packages"][1]["source"], identity);
        assert_eq!(graph["packages"][2]["source"], identity);
    }
}
