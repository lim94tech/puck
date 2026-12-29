use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};

use crate::config::Config;
use crate::db::Db;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub active_tasks: Arc<Mutex<HashSet<String>>>,
    pub cancels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    /// Serializes task-type changes (cancel old run → reset → restart) so two concurrent
    /// requests cannot reset/start the same task twice.
    pub workflow_change_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes feedback → iteration task conversion so a double click cannot create
    /// two tasks for the same feedback item.
    pub feedback_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-repo async locks for the shared Git object cache (storage.rs). Keyed by repo id so
    /// cloning one repo never blocks another repo's cache.
    pub repo_cache_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    pub sse_tx: broadcast::Sender<()>,
}

