//! The operator's standing acts (operator acts §5.1): the command lines this
//! host runs for a matching `free_form` act with no approval of its own.
//!
//! They live in `standing-acts.db` beside the channel store, so the sandbox
//! mask that hides the channel keys hides the database and its sidecars from
//! agents and plugin children. Every change is the operator's: the governed
//! catalogue admits the operator alone, and an agent envelope is refused here
//! too. An absent database reads as no standing act.
//!
//! Until the operator adds the first one, the deprecated `[[acts.allow]]`
//! list of the global configuration still applies, read-only. The first
//! `add` retires it for good, so turning off or removing an act never brings
//! an old entry back.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_config::{ActAllowEntry, ActAllowFields, ActAllowList, ConfigRoots, ResolvedConfig};
use orbit_store::standing_act::{FILE_NAME, StandingActStore};
use std::path::{Path, PathBuf};

use super::store;
use crate::runtime::Base;

pub use orbit_store::contract::{StandingAct, StandingActFields};

/// The fields an `orbit decision act update` changes; `None` keeps one.
#[derive(Debug, Clone, Default)]
pub struct StandingActChange {
    /// The line pattern.
    pub line: Option<String>,
    /// The directory it runs in.
    pub cwd: Option<PathBuf>,
    /// The branch its checkout must be on; `Some(None)` drops the rule.
    pub branch: Option<Option<String>>,
    /// Whether only a resident of the checkout's workspace may use it.
    pub resident_only: Option<bool>,
    /// Whether each use waits for its own approval.
    pub require_approval: Option<bool>,
    /// Its time limit in seconds; `Some(None)` drops it.
    pub timeout_seconds: Option<Option<u64>>,
}

/// What `orbit decision act` can be asked to do to the host's standing acts.
#[derive(Debug, Clone)]
pub enum StandingActCommand {
    /// Every standing act, on or off.
    List,
    /// Add one.
    Add(StandingActFields),
    /// Change the named fields of one.
    Update {
        /// The act's id.
        id: i64,
        /// The fields to change.
        change: StandingActChange,
    },
    /// Turn one on or off.
    SetEnabled {
        /// The act's id.
        id: i64,
        /// The requested state.
        enabled: bool,
    },
    /// Remove one.
    Remove {
        /// The act's id.
        id: i64,
    },
}

/// The host's standing acts as the operator surfaces show them.
#[derive(Debug, Clone)]
pub struct StandingActList {
    /// Every standing act, in the order a line is matched against them.
    pub acts: Vec<StandingAct>,
    /// The deprecated `[[acts.allow]]` entries still in force: none once the
    /// host has added a standing act.
    pub legacy: Vec<ActAllowEntry>,
}

/// One change to the host's standing acts.
#[derive(Debug, Clone)]
pub struct StandingActWritten {
    /// The act after the change, or as it was when removed.
    pub act: StandingAct,
    /// How many deprecated `[[acts.allow]]` entries this change retired.
    pub legacy_retired: usize,
}

/// This host's standing acts.
pub(crate) struct StandingActs<'a>(pub(crate) &'a Base);

impl StandingActs<'_> {
    /// The acts that may settle a line now, in match order.
    pub(crate) fn live(&self) -> Result<ActAllowList, OrbitError> {
        let Some(acts) = self.stored()? else {
            return self.legacy();
        };
        // One unreadable act refuses the list: skipping it could let a later
        // act settle a line it would have held for an approval.
        acts.iter()
            .filter(|act| act.fields.enabled)
            .map(|act| admitted(act.id, &act.fields))
            .collect::<Result<Vec<_>, _>>()
            .map(ActAllowList::new)
    }

    /// Every standing act, with the deprecated entries still in force.
    pub(crate) fn list(&self) -> Result<StandingActList, OrbitError> {
        Ok(match self.stored()? {
            Some(acts) => StandingActList {
                acts,
                legacy: Vec::new(),
            },
            None => StandingActList {
                acts: Vec::new(),
                legacy: self.legacy()?.entries().to_vec(),
            },
        })
    }

    /// Add a standing act as `operator`.
    pub(crate) fn add(
        &self,
        fields: StandingActFields,
        operator: &str,
    ) -> Result<StandingActWritten, OrbitError> {
        self.refuse_agent()?;
        let fields = checked(fields)?;
        let legacy_retired = match self.stored()? {
            Some(_) => 0,
            None => self.legacy()?.entries().len(),
        };
        let act = self.open()?.add(&fields, operator, Utc::now())?;
        Ok(StandingActWritten {
            act,
            legacy_retired,
        })
    }

    /// Change the named fields of act `id` as `operator`.
    pub(crate) fn update(
        &self,
        id: i64,
        change: StandingActChange,
        operator: &str,
    ) -> Result<StandingActWritten, OrbitError> {
        self.write(id, operator, |mut fields| {
            if let Some(line) = change.line {
                fields.line = line;
            }
            if let Some(cwd) = change.cwd {
                fields.cwd = cwd.display().to_string();
            }
            if let Some(branch) = change.branch {
                fields.branch = branch;
            }
            if let Some(resident_only) = change.resident_only {
                fields.resident_only = resident_only;
            }
            if let Some(require_approval) = change.require_approval {
                fields.require_approval = require_approval;
            }
            if let Some(timeout_seconds) = change.timeout_seconds {
                fields.timeout_seconds = timeout_seconds;
            }
            checked(fields)
        })
    }

    /// Turn act `id` on or off as `operator`. Only turning one on checks it,
    /// so an act this version no longer admits can still be turned off.
    pub(crate) fn set_enabled(
        &self,
        id: i64,
        enabled: bool,
        operator: &str,
    ) -> Result<StandingActWritten, OrbitError> {
        self.write(id, operator, |fields| {
            let fields = StandingActFields { enabled, ..fields };
            if enabled { checked(fields) } else { Ok(fields) }
        })
    }

    /// Remove act `id`.
    pub(crate) fn remove(&self, id: i64) -> Result<StandingActWritten, OrbitError> {
        self.refuse_agent()?;
        Ok(StandingActWritten {
            act: self.existing(id)?.remove(id)?,
            legacy_retired: 0,
        })
    }

    fn write(
        &self,
        id: i64,
        operator: &str,
        change: impl FnOnce(StandingActFields) -> Result<StandingActFields, OrbitError>,
    ) -> Result<StandingActWritten, OrbitError> {
        self.refuse_agent()?;
        Ok(StandingActWritten {
            act: self
                .existing(id)?
                .update(id, operator, Utc::now(), change)?,
            legacy_retired: 0,
        })
    }

    /// The host's own acts, or `None` while it has never added one.
    fn stored(&self) -> Result<Option<Vec<StandingAct>>, OrbitError> {
        let Some(path) = store::private_store_file(&self.0.global_root(), FILE_NAME)? else {
            return Ok(None);
        };
        let acts = StandingActStore::open_read_only(&path)?;
        if !acts.ever_added()? {
            return Ok(None);
        }
        acts.list().map(Some)
    }

    /// The deprecated list, from the global configuration only.
    fn legacy(&self) -> Result<ActAllowList, OrbitError> {
        ResolvedConfig::load(
            self.0.env(),
            &ConfigRoots::global_only(self.0.global_root()),
        )
        .map(|config| config.legacy_act_allow)
    }

    /// Open the database to write it, creating it on first use.
    fn open(&self) -> Result<StandingActStore, OrbitError> {
        let global_root = self.0.global_root();
        store::private_store_file(&global_root, FILE_NAME)?;
        StandingActStore::open(&store::create_private_store_dir(&global_root)?.join(FILE_NAME))
    }

    /// Open the database that holds act `id`; a host without one has no act
    /// to change, and a refused change creates nothing.
    fn existing(&self, id: i64) -> Result<StandingActStore, OrbitError> {
        match store::private_store_file(&self.0.global_root(), FILE_NAME)? {
            Some(path) => StandingActStore::open(&path),
            None => Err(OrbitError::InvalidInput(format!(
                "no standing act has id {id}"
            ))),
        }
    }

    fn refuse_agent(&self) -> Result<(), OrbitError> {
        if agent_context_declared(self.0.env()) {
            return Err(OrbitError::PolicyDenied(
                "changing a standing act is the operator's: it is refused from an agent \
                 envelope, so no running code can approve its own command lines"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// `fields` as they are stored, or why no standing act may have them. A
/// directory that exists is stored on its physical path, which is what a
/// raised act records.
fn checked(mut fields: StandingActFields) -> Result<StandingActFields, OrbitError> {
    if let Ok(physical) = Path::new(fields.cwd.trim()).canonicalize() {
        fields.cwd = physical.display().to_string();
    }
    let entry = ActAllowEntry::admit(ActAllowFields {
        name: "the standing act".to_string(),
        ..entry_fields(0, &fields)?
    })
    .map_err(|why| OrbitError::InvalidInput(format!("the standing act {why}")))?;
    Ok(StandingActFields {
        line: entry.line,
        cwd: entry.cwd.display().to_string(),
        branch: entry.branch,
        ..fields
    })
}

/// Stored act `id` as an entry a line is matched against.
fn admitted(id: i64, fields: &StandingActFields) -> Result<ActAllowEntry, OrbitError> {
    ActAllowEntry::admit(entry_fields(id, fields)?).map_err(|why| {
        OrbitError::Execution(format!(
            "standing act {id} {why}; turn it off with `orbit decision act off {id}`"
        ))
    })
}

fn entry_fields(id: i64, fields: &StandingActFields) -> Result<ActAllowFields, OrbitError> {
    Ok(ActAllowFields {
        name: format!("standing act {id}"),
        line: fields.line.clone(),
        cwd: fields.cwd.clone(),
        branch: fields.branch.clone(),
        resident_only: fields.resident_only,
        require_approval: fields.require_approval,
        timeout_seconds: fields
            .timeout_seconds
            .map(i64::try_from)
            .transpose()
            .map_err(|_| OrbitError::InvalidInput("the time limit is too large".to_string()))?,
    })
}
