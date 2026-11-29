//! Search and indexing core, independent of Herdr.
pub mod adapters;
pub mod availability;
pub mod background;
pub mod chunks;
pub mod contracts;
pub mod domain;
pub mod git;
pub mod index;
pub mod live;
pub mod preview;
pub mod query;
pub mod storage;
pub mod test_support;
pub use contracts::{
    AgentAdapter, CoreError, GitContextProvider, IndexBatch, IndexStore, Priorities, Result,
    ResultPrioritizer, SessionResumer, Store,
};
pub use domain::*;
pub use git::{git_command, GitContextResolver, INHERITED_GIT_ENVIRONMENT};
pub use storage::{
    default_index_path, IndexStatus, IndexedFileState, SqliteStore, DEFAULT_INDEX_RELATIVE_PATH,
};
