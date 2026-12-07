//! canonical logical row operations projected by the local history writers
//! before their local writes. This module performs no encryption. The
//! TypeScript cloud manifest is the only handwritten column classification;
//! the Rust writer consumes its generated copy before it builds these rows.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CLOUD_ROW_VERSION: u8 = 1;

pub type CloudKey = BTreeMap<String, Value>;
pub type CloudValue = BTreeMap<String, Value>;

/// one complete logical row replacement or deletion. puts carry a complete
/// row so the stock Zero custom mutator can use overwrite-by-design `upsert`.
/// `key` is duplicated on puts deliberately: it gives the durable projector a
/// stable identity without rediscovering primary keys from schema metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum CloudRowOp {
    Put {
        version: u8,
        table: String,
        key: CloudKey,
        value: CloudValue,
    },
    Del {
        version: u8,
        table: String,
        key: CloudKey,
    },
}

impl CloudRowOp {
    pub fn put(table: impl Into<String>, primary_key: &[&str], value: CloudValue) -> Result<Self> {
        let table = table.into();
        validate_table(&table)?;
        if primary_key.is_empty() {
            bail!("cloud row {table} has no primary key");
        }
        let mut key = CloudKey::new();
        for column in primary_key {
            let Some(value) = value.get(*column) else {
                bail!("cloud row {table} is missing primary key {column}");
            };
            if value.is_null() {
                bail!("cloud row {table} has null primary key {column}");
            }
            key.insert((*column).to_string(), value.clone());
        }
        Ok(Self::Put {
            version: CLOUD_ROW_VERSION,
            table,
            key,
            value,
        })
    }

    pub fn del(table: impl Into<String>, key: CloudKey) -> Result<Self> {
        let table = table.into();
        validate_table(&table)?;
        if key.is_empty() || key.values().any(Value::is_null) {
            bail!("cloud row {table} has an invalid primary key");
        }
        Ok(Self::Del {
            version: CLOUD_ROW_VERSION,
            table,
            key,
        })
    }

    pub fn table(&self) -> &str {
        match self {
            Self::Put { table, .. } | Self::Del { table, .. } => table,
        }
    }

    pub fn key(&self) -> &CloudKey {
        match self {
            Self::Put { key, .. } | Self::Del { key, .. } => key,
        }
    }

    pub fn value(&self) -> Option<&CloudValue> {
        match self {
            Self::Put { value, .. } => Some(value),
            Self::Del { .. } => None,
        }
    }

    pub fn version(&self) -> u8 {
        match self {
            Self::Put { version, .. } | Self::Del { version, .. } => *version,
        }
    }

    pub fn identity(&self) -> Result<String> {
        Ok(format!(
            "{}:{}",
            self.table(),
            serde_json::to_string(self.key())?
        ))
    }
}

fn validate_table(table: &str) -> Result<()> {
    if table.is_empty()
        || !table
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        bail!("invalid cloud row table {table:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_rows_require_and_preserve_stable_keys() {
        {
            let value = BTreeMap::from([
                ("id".into(), Value::String("m-1".into())),
                ("body".into(), Value::String("plaintext payload".into())),
            ]);
            let op = CloudRowOp::put("message", &["id"], value).unwrap();
            assert_eq!(op.version(), 1);
            assert_eq!(op.key().get("id"), Some(&Value::String("m-1".into())));
            assert_eq!(op.identity().unwrap(), "message:{\"id\":\"m-1\"}");
        }

        {
            assert!(CloudRowOp::put("message", &["id"], BTreeMap::new()).is_err());
            assert!(
                CloudRowOp::put(
                    "message",
                    &["id"],
                    BTreeMap::from([("id".into(), Value::Null)])
                )
                .is_err()
            );
        }
    }
}
