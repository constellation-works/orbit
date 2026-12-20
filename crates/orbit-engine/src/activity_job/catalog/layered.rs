use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::CatalogError;

#[derive(Debug, Clone)]
pub(super) struct LayeredCatalog<T> {
    pub(super) entries: BTreeMap<String, T>,
    pub(super) sources: BTreeMap<String, PathBuf>,
}

impl<T> LayeredCatalog<T> {
    pub(super) fn load_dir<A, F>(
        &mut self,
        dir: &Path,
        adapter: &A,
        include_name: F,
        withdrawn_names: &BTreeSet<String>,
    ) -> Result<Vec<PathBuf>, CatalogError>
    where
        A: CatalogAdapter<Asset = T>,
        F: FnMut(&str) -> bool,
    {
        self.load_dir_inner(dir, adapter, include_name, None, withdrawn_names)
    }

    pub(super) fn load_dir_best_effort<A, F>(
        &mut self,
        dir: &Path,
        adapter: &A,
        include_name: F,
        errors: &mut Vec<CatalogError>,
        withdrawn_names: &BTreeSet<String>,
    ) -> Result<Vec<PathBuf>, CatalogError>
    where
        A: CatalogAdapter<Asset = T>,
        F: FnMut(&str) -> bool,
    {
        self.load_dir_inner(dir, adapter, include_name, Some(errors), withdrawn_names)
    }

    /// Load an explicit file list as one layer. Duplicate names inside the
    /// list are rejected, and names already in the catalog keep their entry.
    pub(super) fn load_files<A>(
        &mut self,
        files: &[PathBuf],
        adapter: &A,
        withdrawn_names: &BTreeSet<String>,
    ) -> Result<Vec<PathBuf>, CatalogError>
    where
        A: CatalogAdapter<Asset = T>,
    {
        let mut local_entries = BTreeMap::new();
        let mut skipped = Vec::new();
        for path in files {
            if let Some(asset) = read_layer_asset(path, adapter, &mut skipped)? {
                admit_layer_entry(&mut local_entries, adapter, path, asset)?;
            }
        }
        self.publish_layer(local_entries, withdrawn_names, |_| true);
        Ok(skipped)
    }

    pub(super) fn load_files_best_effort<A, F>(
        &mut self,
        files: &[PathBuf],
        adapter: &A,
        include_name: F,
        withdrawn_names: &BTreeSet<String>,
    ) -> (Vec<PathBuf>, Vec<CatalogError>)
    where
        A: CatalogAdapter<Asset = T>,
        F: FnMut(&str) -> bool,
    {
        let mut entries = BTreeMap::new();
        let mut skipped = Vec::new();
        let mut errors = Vec::new();
        let mut duplicates = BTreeSet::new();
        for path in files {
            match read_layer_asset(path, adapter, &mut skipped) {
                Ok(Some(asset)) => {
                    if let Err(error) = admit_layer_entry(&mut entries, adapter, path, asset) {
                        if let CatalogError::DuplicateName { name, .. } = &error {
                            duplicates.insert(name.clone());
                        }
                        errors.push(error);
                    }
                }
                Ok(None) => {}
                Err(error) => errors.push(error),
            }
        }
        self.publish_layer(entries, withdrawn_names, {
            let mut include_name = include_name;
            move |name| !duplicates.contains(name) && include_name(name)
        });
        (skipped, errors)
    }

    fn load_dir_inner<A, F>(
        &mut self,
        dir: &Path,
        adapter: &A,
        include_name: F,
        mut parse_errors: Option<&mut Vec<CatalogError>>,
        withdrawn_names: &BTreeSet<String>,
    ) -> Result<Vec<PathBuf>, CatalogError>
    where
        A: CatalogAdapter<Asset = T>,
        F: FnMut(&str) -> bool,
    {
        let mut local_entries = BTreeMap::new();
        let mut skipped = Vec::new();
        walk_dir(dir, &mut |path| {
            let asset = match read_layer_asset(path, adapter, &mut skipped) {
                Ok(asset) => asset,
                Err(error @ CatalogError::Parse { .. }) => {
                    if let Some(errors) = parse_errors.as_deref_mut() {
                        errors.push(error);
                        return Ok(());
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            if let Some(asset) = asset {
                admit_layer_entry(&mut local_entries, adapter, path, asset)?;
            }
            Ok(())
        })?;

        self.publish_layer(local_entries, withdrawn_names, include_name);
        Ok(skipped)
    }

    fn publish_layer<F>(
        &mut self,
        local_entries: BTreeMap<String, (T, PathBuf)>,
        withdrawn_names: &BTreeSet<String>,
        mut include_name: F,
    ) where
        F: FnMut(&str) -> bool,
    {
        for (name, (spec, path)) in local_entries {
            if withdrawn_names.contains(&name) {
                continue;
            }
            if !include_name(&name) {
                continue;
            }
            if self.sources.contains_key(&name) {
                continue;
            }
            self.sources.insert(name.clone(), path);
            self.entries.insert(name, spec);
        }
    }
}

impl<T> Default for LayeredCatalog<T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            sources: BTreeMap::new(),
        }
    }
}

pub(super) struct LoadedCatalogAsset<T> {
    pub(super) name: String,
    pub(super) spec: T,
}

pub(super) trait CatalogAdapter {
    type Asset;

    fn duplicate_name(&self, name: String, first: PathBuf, second: PathBuf) -> CatalogError;

    fn load(
        &self,
        path: &Path,
        yaml: &str,
        skipped: &mut Vec<PathBuf>,
    ) -> Result<Option<LoadedCatalogAsset<Self::Asset>>, CatalogError>;
}

pub(super) fn walk_dir(
    dir: &Path,
    cb: &mut dyn FnMut(&Path) -> Result<(), CatalogError>,
) -> Result<(), CatalogError> {
    let iter = std::fs::read_dir(dir).map_err(|source| CatalogError::ReadDir {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in iter {
        let entry = entry.map_err(|source| CatalogError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, cb)?;
            continue;
        }
        let is_yaml = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "yaml" || e == "yml");
        if is_yaml {
            cb(&path)?;
        }
    }
    Ok(())
}

fn read_layer_asset<A: CatalogAdapter>(
    path: &Path,
    adapter: &A,
    skipped: &mut Vec<PathBuf>,
) -> Result<Option<LoadedCatalogAsset<A::Asset>>, CatalogError> {
    let yaml = std::fs::read_to_string(path).map_err(|source| CatalogError::ReadFile {
        path: path.to_path_buf(),
        source,
    })?;
    adapter.load(path, &yaml, skipped)
}

fn admit_layer_entry<A: CatalogAdapter>(
    local_entries: &mut BTreeMap<String, (A::Asset, PathBuf)>,
    adapter: &A,
    path: &Path,
    asset: LoadedCatalogAsset<A::Asset>,
) -> Result<(), CatalogError> {
    if let Some((_, prev)) = local_entries.get(&asset.name) {
        return Err(adapter.duplicate_name(asset.name, prev.clone(), path.to_path_buf()));
    }
    local_entries.insert(asset.name, (asset.spec, path.to_path_buf()));
    Ok(())
}
