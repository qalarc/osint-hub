//! Connector implementations + shared ingestion helpers.

pub mod archon;
pub mod exposure;
pub mod breaches;
pub mod browser;
pub mod enrich;
pub mod flowsint;
pub mod glm;
pub mod identity;
pub mod gravatar;
pub mod hudsonrock;
pub mod hub;
pub mod jev;
pub mod laya;
pub mod namesearch;
pub mod openplanter;
pub mod person;
pub mod phone;
pub mod website;
pub mod websearch;

/// Running totals for a task's ingestion work.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct IngestCounts {
    pub entities: usize,
    pub relations: usize,
    pub evidence: usize,
    /// Soft-404 hits kept as evidence only (never graph nodes).
    pub filtered: usize,
}

impl IngestCounts {
    pub fn merge(&mut self, other: &IngestCounts) {
        self.entities += other.entities;
        self.relations += other.relations;
        self.evidence += other.evidence;
        self.filtered += other.filtered;
    }
}

/// Connector health for /api/health: up | down | unset | refused (answered,
/// would not have the key).
pub type HealthMap = std::collections::BTreeMap<String, String>;
