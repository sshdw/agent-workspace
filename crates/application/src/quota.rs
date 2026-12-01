//! Quota command port. Authorization runs inside the persistence transaction.

use std::future::Future;

use crate::task::{Proof, TaskFailure, TaskOutcome};

pub struct WindowInput {
    pub kind: String,
    pub semantics: String,
    pub duration_seconds: Option<i64>,
    pub reset_at: Option<String>,
}

pub struct CreatePool {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    pub provider: String,
    pub safe_provider_reference: String,
    pub metric: String,
    pub unit: String,
    pub window: WindowInput,
    pub visibility: String,
    pub model: Option<String>,
}

pub struct UpdatePool {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub pool_id: [u8; 16],
    pub expected_revision: i64,
    pub visibility: String,
    pub name: Option<String>,
}

pub struct SetPoolMembers {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub pool_id: [u8; 16],
    pub expected_revision: i64,
    pub agent_ids: Vec<[u8; 16]>,
    pub reason: String,
}

pub struct ReportObservation {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub pool_id: [u8; 16],
    pub metric: String,
    pub unit: String,
    pub window: WindowInput,
    pub observed_at: Option<String>,
    pub source_kind: String,
    pub source_ref: String,
    pub confidence: String,
    pub used: Option<String>,
    pub limit: Option<String>,
    pub remaining: Option<String>,
    pub utilization: Option<String>,
    pub availability: String,
    pub rate_limited: bool,
    pub attributable_increment: Option<String>,
    pub model: Option<String>,
    pub overage_basis: Option<String>,
    pub source_observation_id: Option<String>,
}

pub struct ReadPool {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub pool_id: [u8; 16],
}

pub struct ReadAgentQuota {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub agent_id: [u8; 16],
}

pub struct ListQuota {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub limit: i64,
    pub cursor: Option<String>,
    pub agent_id: Option<[u8; 16]>,
    pub project_id: Option<[u8; 16]>,
    pub pool_id: Option<[u8; 16]>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub oldest: bool,
}

pub struct CreateBudget {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    pub metric: String,
    pub unit: String,
    pub window: WindowInput,
    pub limit: String,
    pub project_id: Option<[u8; 16]>,
    pub pool_id: Option<[u8; 16]>,
}

pub struct UpdateBudget {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub budget_id: [u8; 16],
    pub expected_revision: i64,
    pub name: String,
    pub metric: String,
    pub unit: String,
    pub window: WindowInput,
    pub limit: String,
    pub project_id: Option<[u8; 16]>,
    pub pool_id: Option<[u8; 16]>,
}

pub struct CreateAlertRule {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub pool_id: [u8; 16],
    pub threshold: String,
    pub metric: String,
    pub enabled: bool,
}

pub struct UpdateAlertRule {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub rule_id: [u8; 16],
    pub expected_revision: i64,
    pub pool_id: [u8; 16],
    pub threshold: String,
    pub metric: String,
    pub enabled: bool,
}

pub trait QuotaStore: Clone + Send + Sync + 'static {
    fn create_pool(
        &self,
        command: CreatePool,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn update_pool(
        &self,
        command: UpdatePool,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn set_members(
        &self,
        command: SetPoolMembers,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn report_observation(
        &self,
        command: ReportObservation,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_pools(
        &self,
        command: ListQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn get_pool(
        &self,
        command: ReadPool,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn get_agent_quota(
        &self,
        command: ReadAgentQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_observations(
        &self,
        command: ListQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_budgets(
        &self,
        command: ListQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn create_budget(
        &self,
        command: CreateBudget,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn update_budget(
        &self,
        command: UpdateBudget,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_alert_rules(
        &self,
        command: ListQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn create_alert_rule(
        &self,
        command: CreateAlertRule,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn update_alert_rule(
        &self,
        command: UpdateAlertRule,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_alerts(
        &self,
        command: ListQuota,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
