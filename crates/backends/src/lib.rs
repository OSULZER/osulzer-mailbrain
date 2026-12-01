//! Real backends for the core traits: fastembed embeddings and the LanceDB vector store.

mod fastembed_provider;
mod lance_store;

pub use fastembed_provider::FastembedProvider;
pub use lance_store::LanceStore;
