//! registry-order: 10
//! Node-local backup targets. No new API privileges: backups still use the caller's login.
use crate::{
    api::ApiClient,
    output::{print_single, OutputFormat},
};
use anyhow::{ensure, Context, Result};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Manage named backup directories on this host
    Datastore {
        #[command(subcommand)]
        command: crate::commands::datastore::Action,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Datastore { command } => run(command, ctx.api, ctx.output).await,
        }
    }
}


const REGISTRY: &str = "/etc/horcrux/datastores";
const MARKER: &str = ".horcrux-store";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    Dedup,
    Zstd,
    Gzip,
    None,
}

#[derive(Debug, Serialize, Deserialize)]
struct Store {
    name: String,
    path: PathBuf,
    compression: Compression,
    comment: String,
    identity: String,
}

#[derive(Subcommand)]
pub enum Action {
    /// List registered datastores and their availability
    List,
    /// Show one datastore, including its archive path
    Show { name: String },
    /// Change defaults for future backups
    Edit {
        name: String,
        #[arg(long, value_enum)]
        compression: Option<Compression>,
        #[arg(long)]
        comment: Option<String>,
    },
    /// Unregister a datastore without deleting its directory or backups
    Remove { name: String },
    /// Create a private directory under an existing trusted parent
    Create {
        name: String,
        path: PathBuf,
        #[arg(long, value_enum, default_value = "dedup")]
        compression: Compression,
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Back up a guest using this datastore's settings
    Backup {
        name: String,
        guest: String,
        #[arg(long,default_value="snapshot", value_parser=["snapshot","stop","suspend"])]
        mode: String,
        #[arg(long)]
        protected: bool,
    },
}

fn config(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "invalid datastore name"
    );
    Ok(root.join(format!("{name}.json")))
}

fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}

fn create(
    root: &Path,
    name: String,
    path: PathBuf,
    compression: Compression,
    comment: String,
) -> Result<Store> {
    let dest = config(root, &name)?;
    ensure!(
        path.is_absolute() && path.file_name().is_some(),
        "use an absolute path to a new directory"
    );
    ensure!(!dest.try_exists()?, "datastore already exists");
    let mut id = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
    let identity = u128::from_le_bytes(id).to_string();
    if !root.try_exists()? {
        private_dir(root)?;
    }
    let parent = path.parent().context("missing parent")?.canonicalize()?;
    let path = parent.join(path.file_name().context("missing directory name")?);
    let store = Store {
        name,
        path,
        compression,
        comment,
        identity,
    };
    let bytes = serde_json::to_vec_pretty(&store)?;
    private_dir(&store.path)?;
    let marker = store.path.join(MARKER);
    let result = (|| -> Result<()> {
        fs::File::create_new(&marker)?.write_all(store.identity.as_bytes())?;
        let temp = root.join(format!(".{}", store.identity));
        let mut file = fs::File::create_new(&temp)?;
        let result = file
            .write_all(&bytes)
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::hard_link(&temp, dest));
        let _ = fs::remove_file(temp);
        result?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(marker);
        let _ = fs::remove_dir(&store.path);
        return Err(e);
    }
    Ok(store)
}

fn load(root: &Path, name: &str) -> Result<Store> {
    let store: Store = serde_json::from_slice(&fs::read(config(root, name)?)?)?;
    ensure!(
        store.name == name && store.path.is_absolute(),
        "invalid datastore configuration"
    );
    Ok(store)
}

fn online(store: &Store) -> Result<()> {
    ensure!(
        fs::read_to_string(store.path.join(MARKER)).context("datastore is offline")?
            == store.identity,
        "datastore identity mismatch"
    );
    Ok(())
}

fn details(store: &Store) -> Result<Value> {
    let mut v = serde_json::to_value(store)?;
    v["online"] = json!(online(store).is_ok());
    Ok(v)
}

fn list(root: &Path) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if root.try_exists()? {
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .context("invalid store filename")?;
                rows.push(details(&load(root, name)?)?);
            }
        }
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(rows)
}

fn change(
    root: &Path,
    name: &str,
    edit: Option<(Option<Compression>, Option<String>)>,
) -> Result<Value> {
    let path = config(root, name)?;
    // Serialize edits and removals even when the datastore itself is offline.
    let lock = fs::File::open(root)?;
    lock.lock()?;
    let mut store = load(root, name)?;
    let Some((compression, comment)) = edit else {
        fs::remove_file(path)?;
        return Ok(json!({"removed": name, "retained_path": store.path}));
    };
    ensure!(
        compression.is_some() || comment.is_some(),
        "supply --compression or --comment"
    );
    if let Some(c) = compression {
        store.compression = c;
    }
    if let Some(c) = comment {
        store.comment = c;
    }
    let bytes = serde_json::to_vec_pretty(&store)?;
    // the registry file keeps its mode; the new content comes in through a private temporary file of its own
    // (created new, fsync, rename), so a crashed or parallel edit never leaves or shares a fixed ".edit-<pid>" name
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&path).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644)
    };
    horcrux_private_tmp::write_atomic(&path, &bytes, Some(mode))?;
    details(&store)
}

pub async fn run(action: Action, api: &ApiClient, output: &str) -> Result<()> {
    ensure!(
        api.public_url() == "https://localhost",
        "datastore commands run on the local node only"
    );
    ensure!(crate::api::running_as_root(), "run on the node as root");
    let root = Path::new(REGISTRY);
    let format = OutputFormat::from_str(output);
    match action {
        Action::List => print_single(&list(root)?, format),
        Action::Show { name } => print_single(&details(&load(root, &name)?)?, format),
        Action::Edit {
            name,
            compression,
            comment,
        } => print_single(&change(root, &name, Some((compression, comment)))?, format),
        Action::Remove { name } => print_single(&change(root, &name, None)?, format),
        Action::Create {
            name,
            path,
            compression,
            comment,
        } => print_single(&create(root, name, path, compression, comment)?, format),
        Action::Backup {
            name,
            guest,
            mode,
            protected,
        } => {
            let store = load(root, &name)?;
            online(&store)?;
            let backup:Value=api.post("/api/backups",&json!({"target_id":guest,"storage":store.path,"compression":store.compression,"mode":mode,"protected":protected})).await?;
            print_single(&backup, format)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_identity_and_no_overwrite() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("config");
        let path = d.path().join("data");
        let make = |name: &str, p: &Path| {
            create(
                &root,
                name.to_string(),
                p.to_owned(),
                Compression::Dedup,
                String::new(),
            )
        };
        assert!(make("../bad", &path).is_err());
        assert!(make("store", d.path()).is_err());
        make("store", &path).unwrap();
        assert!(make("store", &d.path().join("other")).is_err());
        let store = load(&root, "store").unwrap();
        online(&store).unwrap();
        fs::write(path.join(MARKER), "other").unwrap();
        assert!(online(&store).is_err());
        assert_eq!(list(&root).unwrap()[0]["online"], false);
        change(
            &root,
            "store",
            Some((Some(Compression::Zstd), Some("new".into()))),
        )
        .unwrap();
        assert_eq!(load(&root, "store").unwrap().comment, "new");
        assert_eq!(list(&root).unwrap()[0]["compression"], "zstd");
        fs::write(path.join("backup"), "data").unwrap();
        change(&root, "store", None).unwrap();
        assert!(list(&root).unwrap().is_empty());
        assert_eq!(fs::read(path.join("backup")).unwrap(), b"data");
    }

    #[test]
    fn sixteen_threads_editing_one_datastore_leave_a_whole_file_and_no_temporary_file() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("config");
        let path = d.path().join("data");
        create(&root, "store".into(), path, Compression::Dedup, String::new()).unwrap();
        let hs: Vec<_> = (0..16)
            .map(|t| {
                let root = root.clone();
                std::thread::spawn(move || {
                    for n in 0..10 {
                        change(&root, "store", Some((None, Some(format!("t{t}-{n}"))))).unwrap();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert!(load(&root, "store").unwrap().comment.starts_with('t'));
        let names: Vec<_> = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 1, "left in the registry: {names:?}");
    }
}
