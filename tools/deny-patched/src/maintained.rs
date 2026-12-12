//! Maintenance provenance for VM Remote Console's exact in-house D-Bus snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{array, field, str_field};

const FORGE_REVISION: &str = "d48b15ef402cc8f263ab04aa35cd52a092c2538f";

struct Snapshot {
    name: &'static str,
    version: &'static str,
    path: &'static str,
    digest: &'static str,
}

const SNAPSHOTS: &[Snapshot] = &[
    Snapshot {
        name: "zvariant",
        version: "5.15.1",
        path: "patches/zvariant-5.15.1",
        digest: "ee3c81c439476f2c18457515e1544aebec028703826b2fa27e73ade27a59d513",
    },
    Snapshot {
        name: "zvariant_derive",
        version: "5.15.1",
        path: "patches/zvariant_derive-5.15.1",
        digest: "5995fb33d4fd781f1985d2cb120efeb8ba4a78cb39b0e03b2c4d861a8c7d33fa",
    },
    Snapshot {
        name: "zbus_names",
        version: "4.3.5",
        path: "patches/zbus_names-4.3.5",
        digest: "2f7f99762842d86a58f15b57d8811da4c228f7bc5f88a2625b393806c2712624",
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
            "[package]\nname = \"zvariant\"\nversion = \"5.15.1\"\n",
        )
        .unwrap();
        let mut graph = json!({"packages": [{
            "id": "a", "name": "zvariant", "version": "5.15.1", "source": super::super::CRATES_IO,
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
            {"id": "local-zvariant", "name": "zvariant", "source": identity},
            {"id": "registry-zvariant", "name": "zvariant", "source": identity},
            {"id": "other-patch", "name": "unrelated", "source": identity}
        ]});
        use_actual_sources(&mut graph, &BTreeSet::from(["local-zvariant".into()]));
        assert!(graph["packages"][0]["source"].is_null());
        assert_eq!(graph["packages"][1]["source"], identity);
        assert_eq!(graph["packages"][2]["source"], identity);
    }
}
