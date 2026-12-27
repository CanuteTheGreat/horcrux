//! The few things the migration does to the node database, behind a trait so tests can use a real sqlite file or a fake.

use super::inventory::Inventory;
use serde_json::Value;
use std::path::Path;

pub trait Db {
    /// A consistent copy of the whole database (sqlite `VACUUM INTO`); works while the API has it open.
    fn snapshot(&self, dst: &Path) -> Result<(), String>;
    /// `hardware.nets` of one VM.
    fn nets(&self, vm: &str) -> Result<Value, String>;
    fn set_nets(&self, vm: &str, nets: &Value) -> Result<(), String>;
    /// sha256 over every guest row's id, name, memory, cpus, disks (NICs excluded).
    fn guest_digest(&self) -> Result<String, String>;
    fn inventory(&self) -> Result<Inventory, String>;
}

/// Domain-side adoption. The domains lane's `domain::adopt` plugs in here; until it exists adoption is the manifest alone.
pub trait DomainBackend {
    /// Returns the id of the Domain record, if one was made.
    fn adopt(&mut self, g: &super::manifest::MGuest) -> Result<Option<String>, String>;
    fn unadopt(&mut self, g: &super::manifest::MGuest) -> Result<(), String>;
}

/// No domain code on this machine yet: nothing to do beyond the manifest.
pub struct ManifestOnly;

impl DomainBackend for ManifestOnly {
    fn adopt(&mut self, _g: &super::manifest::MGuest) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn unadopt(&mut self, _g: &super::manifest::MGuest) -> Result<(), String> {
        Ok(())
    }
}
