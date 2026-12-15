use super::*;

impl TaskRoute {
    pub(crate) fn for_role(role: &Role, coordinator: Option<Arc<dyn OwnerCoordinator>>) -> Self {
        role.coordination(|invocation| OwnerRoute::new(Arc::clone(invocation), coordinator))
    }

    pub(crate) fn owner(&self) -> Option<&OwnerRoute> {
        match self {
            Self::Claimed(route) => Some(route),
            Self::Local | Self::Replica(_) => None,
        }
    }

    pub(crate) fn owner_mut(&mut self) -> Option<&mut OwnerRoute> {
        match self {
            Self::Claimed(route) => Some(route),
            Self::Local | Self::Replica(_) => None,
        }
    }
}

impl Stored {
    /// Refuse control-plane work in a replica checkout or claimed worker.
    pub fn ensure_coordination_task_write_permitted(&self) -> Result<(), OrbitError> {
        self.base().ensure_registered_record_workspace()?;
        self.task().writer().map(|_| ())
    }
}

/// One worker's reads through its owner route.
pub(super) struct OwnerRead<'a> {
    pub(super) route: &'a OwnerRoute,
    /// This worker's repository root.
    pub(super) checkout: &'a Path,
}

impl OwnerRead<'_> {
    /// The named projection of task `id`.
    pub(super) fn projection<T: serde::de::DeserializeOwned>(
        &self,
        id: &str,
        projection: &str,
    ) -> Result<T, OrbitError> {
        self.request(json!({"id": id, "_worker_read": projection}))
    }

    pub(super) fn request<T: serde::de::DeserializeOwned>(
        &self,
        request: Value,
    ) -> Result<T, OrbitError> {
        self.tool_request("orbit.task.show", request)
    }

    pub(super) fn tool_request<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        request: Value,
    ) -> Result<T, OrbitError> {
        self.route.read(self.checkout, tool, request)
    }

    /// The owner answers `Option<Task>`: `null` for a dangling or foreign
    /// prerequisite. An older owner instead refuses that case with `owner
    /// dependency unavailable`; treat that exact refusal as the same missing
    /// answer rather than a failure.
    pub(super) fn dependency(&self, id: &str) -> Result<Option<Task>, OrbitError> {
        match self.projection(id, "dependency") {
            Ok(task) => Ok(task),
            Err(error) if is_legacy_dependency_unavailable(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub(super) enum Chosen<'a> {
    Local(&'a OrbitStores),
    Owner(OwnerRead<'a>),
}

impl<'a> TaskAccess<'a> {
    pub(super) fn visible_read(&self) -> Option<Chosen<'a>> {
        match &self.stored.task_route {
            TaskRoute::Local => Some(Chosen::Local(&self.stored.stores)),
            TaskRoute::Replica(_) => None,
            TaskRoute::Claimed(route) => Some(Chosen::Owner(OwnerRead {
                route,
                checkout: &self.stored.base.paths().repo_root,
            })),
        }
    }

    /// Direct task and history reads also use the local store on a replica.
    pub(super) fn chosen(&self) -> Chosen<'a> {
        self.visible_read()
            .unwrap_or(Chosen::Local(&self.stored.stores))
    }
}

/// Whether `error` is an older owner's refusal of an unavailable dependency
/// projection, which a current owner answers as `null` instead.
fn is_legacy_dependency_unavailable(error: &OrbitError) -> bool {
    let text = error.to_string();
    text.contains("owner dependency unavailable")
}

pub(super) fn task_not_found(id: &str) -> OrbitError {
    OrbitError::not_found(NotFoundKind::Task, id.to_string())
}
