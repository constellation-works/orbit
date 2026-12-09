//! Resolve a friction reference to the stored report it names.
//!
//! A caller can name a report three ways:
//!
//! - its canonical hub ID, `FR-0001`, optionally qualified with the owner
//!   hub as `<hub>/FR-0001`;
//! - a workspace-qualified legacy address, `<workspace>:F2026-12-001`, where
//!   the workspace is a registered selector or a stored workspace ID, which
//!   keeps renamed and retired origins addressable;
//! - a bare legacy ID, `F2026-12-001`, which keeps its scoped meaning: the
//!   caller's own workspace.
//!
//! The caller passes the reach its authority grants. A report outside that
//! reach answers exactly like a missing one, so guessing a canonical ID or an
//! alias reveals nothing. Resolution never picks between colliding monthly
//! IDs: a bare ID missing from the caller's workspace is refused, and the
//! refusal lists the qualified addresses the caller may use instead.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::{FrictionRepository, Snapshot};
use orbit_types::identity::is_valid_friction_id;

use super::{WorkspaceFrictions, files_root, store_for};
use crate::RuntimeKernel;
use crate::stored::Stored;
use crate::workspace::catalog::WorkspaceScope;

/// Which workspace partitions a caller's friction references may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrictionReach {
    /// Only the caller's own workspace, as for a managed run or a claimed
    /// worker.
    Workspace,
    /// Every workspace partition in this hub's store.
    Hub,
}

impl FrictionReach {
    fn admits(self, own: &str, workspace_id: &str) -> bool {
        match self {
            Self::Workspace => own == workspace_id,
            Self::Hub => true,
        }
    }
}

/// The stored report a reference resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFriction {
    /// The workspace partition that stores the report.
    pub workspace_id: String,
    /// The report's legacy monthly ID inside that partition.
    pub friction_id: String,
    /// The report's canonical hub ID, once one is assigned.
    pub canonical_id: Option<String>,
    /// Whether the partition is the caller's own workspace.
    pub local: bool,
}

/// The report store of a resolved partition, and the registered runtime that
/// owns it when the partition is not the caller's.
pub struct FrictionPartition {
    /// Operations bound to the partition.
    pub frictions: WorkspaceFrictions,
    /// The owning workspace's runtime. `None` for the caller's own partition
    /// and for a partition whose workspace is no longer registered here.
    pub owner: Option<RuntimeKernel>,
}

enum Reference<'a> {
    Canonical {
        hub: Option<&'a str>,
        sequence: u64,
    },
    Qualified {
        workspace: &'a str,
        friction_id: &'a str,
    },
    Bare(&'a str),
}

impl RuntimeKernel {
    pub fn resolve_friction_reference(
        &self,
        reference: &str,
        reach: FrictionReach,
    ) -> Result<ResolvedFriction, OrbitError> {
        self.stored().resolve_friction_reference(reference, reach)
    }

    pub fn friction_partition(
        &self,
        resolved: &ResolvedFriction,
    ) -> Result<FrictionPartition, OrbitError> {
        self.stored().friction_partition(resolved)
    }
}

impl Stored {
    /// Resolve `reference` to one stored report within `reach`.
    pub fn resolve_friction_reference(
        &self,
        reference: &str,
        reach: FrictionReach,
    ) -> Result<ResolvedFriction, OrbitError> {
        let raw = reference.trim();
        let own = self.base().workspace_id()?;
        let missing = || OrbitError::not_found(NotFoundKind::Friction, raw);
        let store = self.sqlite_store()?;
        let snapshot = store.read()?;
        let records = snapshot.friction();
        let (workspace_id, friction_id) = match parse(raw)? {
            Reference::Canonical { hub, sequence } => {
                if let Some(hub) = hub
                    && self.automation_machine_identity() != Some(hub)
                {
                    // Another hub's sequence: never substitute this hub's
                    // report with the same number.
                    return Err(OrbitError::not_found_with_guidance(
                        NotFoundKind::Friction,
                        raw,
                        format!("it belongs to hub `{hub}`; look it up there"),
                    ));
                }
                records
                    .legacy_key_of_canonical(sequence)?
                    .ok_or_else(missing)?
            }
            Reference::Qualified {
                workspace,
                friction_id,
            } => {
                let partition = self
                    .friction_partition_id(workspace, &own, reach, &records)?
                    .ok_or_else(missing)?;
                (partition, friction_id.to_string())
            }
            Reference::Bare(friction_id) => {
                if records.get(&own, friction_id)?.is_none() {
                    return Err(bare_miss(raw, &own, reach, &records)?);
                }
                (own.clone(), friction_id.to_string())
            }
        };
        if !reach.admits(&own, &workspace_id) || records.get(&workspace_id, &friction_id)?.is_none()
        {
            return Err(missing());
        }
        let canonical_id = records
            .canonical_ids(&workspace_id, &[friction_id.as_str()])?
            .remove(&friction_id);
        let local = workspace_id == own;
        Ok(ResolvedFriction {
            workspace_id,
            friction_id,
            canonical_id,
            local,
        })
    }

    /// The report store of a resolved partition, with its owning runtime
    /// when the partition is another workspace still registered here.
    pub fn friction_partition(
        &self,
        resolved: &ResolvedFriction,
    ) -> Result<FrictionPartition, OrbitError> {
        if resolved.local {
            return Ok(FrictionPartition {
                frictions: store_for(self)?,
                owner: None,
            });
        }
        let owner = self.registered_friction_owner(&resolved.workspace_id)?;
        let files_root = match &owner {
            Some(owner) => files_root(owner.base()),
            // A retired workspace has no taxonomy to load; its reports stay
            // readable, and writes are refused before they need one.
            None => self.base().data_root().join("frictions"),
        };
        Ok(FrictionPartition {
            frictions: WorkspaceFrictions::open(
                self.sqlite_store()?,
                resolved.workspace_id.clone(),
                files_root,
            )?,
            owner,
        })
    }

    /// The stored partition a workspace selector names, or `None` when no
    /// partition within `reach` matches it.
    fn friction_partition_id(
        &self,
        selector: &str,
        own: &str,
        reach: FrictionReach,
        records: &FrictionRepository<'_, Snapshot<'_>>,
    ) -> Result<Option<String>, OrbitError> {
        let own_logical = self
            .base()
            .workspace_runtime_binding()
            .map(|binding| binding.logical_workspace_id.as_str());
        if selector == own || Some(selector) == own_logical {
            return Ok(Some(own.to_string()));
        }
        // A stored workspace ID stays addressable after its workspace is
        // renamed or retired.
        if reach == FrictionReach::Hub && records.holds_workspace(selector)? {
            return Ok(Some(selector.to_string()));
        }
        let Some(catalog) = self.workspace_catalog() else {
            return Ok(None);
        };
        let targets =
            match catalog.resolve_scope(&WorkspaceScope::Selectors(vec![selector.to_string()])) {
                Ok(targets) => targets,
                // An unknown selector reads like a missing report.
                Err(_) => return Ok(None),
            };
        let Some(target) = targets.into_iter().next() else {
            return Ok(None);
        };
        if target.workspace_id == own || Some(target.workspace_id.as_str()) == own_logical {
            return Ok(Some(own.to_string()));
        }
        if reach == FrictionReach::Workspace {
            return Ok(None);
        }
        Ok(Some(catalog.open(&target)?.workspace_id()?))
    }

    /// The registered runtime whose workspace stores `workspace_id`.
    fn registered_friction_owner(
        &self,
        workspace_id: &str,
    ) -> Result<Option<RuntimeKernel>, OrbitError> {
        let Some(catalog) = self.workspace_catalog() else {
            return Ok(None);
        };
        for target in catalog.resolve_scope(&WorkspaceScope::AllRegistered)? {
            if target.workspace_id != workspace_id {
                continue;
            }
            let owner = catalog.open(&target)?;
            if owner.workspace_id()? == workspace_id {
                return Ok(Some(owner));
            }
        }
        Ok(None)
    }
}

/// Parse `FR-NNNN`: the uppercase prefix and a positive sequence written with
/// at least four digits and no extra leading zeros.
pub fn parse_canonical_friction_id(raw: &str) -> Option<u64> {
    let digits = raw.strip_prefix("FR-")?;
    if digits.len() < 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let sequence = digits
        .parse::<u64>()
        .ok()
        .filter(|sequence| *sequence > 0)?;
    (format!("FR-{sequence:04}") == raw).then_some(sequence)
}

fn parse(raw: &str) -> Result<Reference<'_>, OrbitError> {
    if let Some(sequence) = parse_canonical_friction_id(raw) {
        return Ok(Reference::Canonical {
            hub: None,
            sequence,
        });
    }
    if let Some((hub, canonical)) = raw.rsplit_once('/')
        && let Some(sequence) = parse_canonical_friction_id(canonical)
        && !hub.trim().is_empty()
    {
        return Ok(Reference::Canonical {
            hub: Some(hub),
            sequence,
        });
    }
    if let Some((workspace, friction_id)) = raw.rsplit_once(':')
        && is_valid_friction_id(friction_id)
        && !workspace.trim().is_empty()
    {
        return Ok(Reference::Qualified {
            workspace: workspace.trim(),
            friction_id,
        });
    }
    if is_valid_friction_id(raw) {
        return Ok(Reference::Bare(raw));
    }
    Err(OrbitError::InvalidInput(format!(
        "friction id must match FYYYY-MM-NNN, FR-NNNN or <workspace>:FYYYY-MM-NNN, got '{raw}'"
    )))
}

/// The refusal for a bare ID the caller's workspace does not hold. Within
/// hub reach it names every qualified address that does hold it, so the
/// caller can choose; it never chooses for them.
fn bare_miss(
    raw: &str,
    own: &str,
    reach: FrictionReach,
    records: &FrictionRepository<'_, Snapshot<'_>>,
) -> Result<OrbitError, OrbitError> {
    if reach == FrictionReach::Workspace {
        return Ok(OrbitError::not_found(NotFoundKind::Friction, raw));
    }
    let choices = records
        .aliases_of(raw)?
        .into_iter()
        .filter(|(workspace_id, _)| workspace_id != own)
        .map(|(workspace_id, canonical)| match canonical {
            Some(canonical) => format!("{canonical} ({workspace_id}:{raw})"),
            None => format!("{workspace_id}:{raw}"),
        })
        .collect::<Vec<_>>();
    if choices.is_empty() {
        return Ok(OrbitError::not_found(NotFoundKind::Friction, raw));
    }
    Ok(OrbitError::not_found_with_guidance(
        NotFoundKind::Friction,
        raw,
        format!(
            "this workspace has no such report; other workspaces do, so name one: {}",
            choices.join(", ")
        ),
    ))
}
