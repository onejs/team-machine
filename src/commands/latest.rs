use anyhow::{Result, bail};

use crate::paths;

pub fn run() -> Result<i32> {
    match paths::read_latest_pointer()? {
        Some(id) => {
            println!("{id}");
            Ok(0)
        }
        None => bail!("no recent Team Machine session recorded"),
    }
}
