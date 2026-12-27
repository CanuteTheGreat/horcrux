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

pub async fn run(action: Action, api: &ApiClient, output: &str) -> Result<()> {
    ensure!(
        api.base_url() == "https://localhost",
        "datastore commands run on the local node only"
    );
    ensure!(crate::api::running_as_root(), "run on the node as root");
    let root = Path::new(REGISTRY);
    let format = OutputFormat::from_str(output);
    match action {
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
    }
}
