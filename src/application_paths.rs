use crate::cache::{CacheClass, CacheManager, CacheStore};
use anyhow::{Result, bail};
use eternalist_apps::{Ingress, ProductIdentity};
use std::path::{Path, PathBuf};

pub const PRODUCT: ProductIdentity = ProductIdentity::declare(
    hrrr_contract::PRODUCT_IDENTIFIER,
    hrrr_contract::PRODUCT_NAME,
);

#[derive(Clone, Debug)]
pub struct ApplicationPaths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub data: PathBuf,
    local_data: PathBuf,
    cache: CacheManager,
}

impl ApplicationPaths {
    /// Resolve HRRR's directories for the platform the process entered through.
    pub fn claim(ingress: &Ingress) -> Result<Self> {
        let platform = eternalist_apps::ApplicationPaths::claim_from(PRODUCT, ingress)?;
        Ok(Self {
            config: platform.config,
            state: platform.state,
            data: platform.data,
            local_data: platform.local_data,
            cache: CacheManager::standard(platform.cache),
        })
    }

    pub fn session_state_path(&self) -> PathBuf {
        // The legacy filename is durable XDG state ABI; only the Rust noun was
        // rectified.
        self.state.join("slate.toml")
    }

    pub fn config_path(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    pub fn views_path(&self) -> PathBuf {
        self.data.join("views.toml")
    }

    pub fn field_cache(&self) -> CacheStore {
        self.cache.store(CacheClass::Field)
    }

    pub fn basemap_cache(&self) -> CacheStore {
        self.cache.store(CacheClass::Basemap)
    }

    pub fn cache_root(&self) -> PathBuf {
        self.cache.root().to_path_buf()
    }

    pub fn basemap_path(&self) -> Result<PathBuf> {
        let path = std::env::var_os("HRRR_BASEMAP_ARCHIVE").map_or_else(
            || managed_basemap(&self.data, &self.local_data),
            PathBuf::from,
        );
        if path.is_absolute() {
            Ok(path)
        } else {
            bail!("HRRR_BASEMAP_ARCHIVE must be an absolute path")
        }
    }

    pub fn basemap_is_external() -> bool {
        std::env::var_os("HRRR_BASEMAP_ARCHIVE").is_some()
    }

    pub fn cache_manager(&self) -> CacheManager {
        self.cache.clone()
    }
}

fn managed_basemap(roaming: &Path, local: &Path) -> PathBuf {
    let local = local
        .join("basemap")
        .join(crate::basemap_artifact::ARCHIVE_NAME);
    let legacy = roaming
        .join("basemap")
        .join(crate::basemap_artifact::ARCHIVE_NAME);
    if local.is_file() || !legacy.is_file() {
        local
    } else {
        legacy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use std::{
        fs::File,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn machine_local_basemaps_supersede_roaming_legacy_archives() -> Result<()> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root =
            std::env::temp_dir().join(format!("hrrr-basemap-root-{}-{nonce}", std::process::id()));
        let roaming = root.join("roaming");
        let local = root.join("local");
        let local_archive = local
            .join("basemap")
            .join(crate::basemap_artifact::ARCHIVE_NAME);
        let legacy_archive = roaming
            .join("basemap")
            .join(crate::basemap_artifact::ARCHIVE_NAME);

        assert_eq!(managed_basemap(&roaming, &local), local_archive);
        std::fs::create_dir_all(legacy_archive.parent().context("legacy parent")?)?;
        let _legacy = File::create(&legacy_archive)?;
        assert_eq!(managed_basemap(&roaming, &local), legacy_archive);
        std::fs::create_dir_all(local_archive.parent().context("local parent")?)?;
        let _local = File::create(&local_archive)?;
        assert_eq!(managed_basemap(&roaming, &local), local_archive);

        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
