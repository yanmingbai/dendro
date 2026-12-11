//! 权限契约（docs/03 D.1–D.3）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::Violation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    #[serde(rename = "T0")]
    T0,
    #[serde(rename = "T1")]
    T1,
    #[serde(rename = "T2")]
    T2,
    #[serde(rename = "T3")]
    T3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeKind {
    Paths,
    Commands,
    Services,
    Devices,
    Network,
    Packages,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub kind: ScopeKind,
    #[serde(default)]
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrantMode {
    Read,
    Write,
    Exec,
    Unattended,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub uses: Option<u64>,
    #[serde(default)]
    pub bytes: Option<u64>,
    #[serde(default)]
    pub domains: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub scope: Scope,
    pub mode: GrantMode,
    /// 无人值守模式必须带额度（C.7.2）
    #[serde(default)]
    pub quota: Option<Quota>,
    #[serde(default)]
    pub reversible: bool,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    pub granted_by: String,
    pub granted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deny {
    pub scope: Scope,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SudoMode {
    Never,
    AskEachTime,
    PreauthorizedList,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoPolicy {
    #[serde(default = "default_sudo_mode")]
    pub mode: SudoMode,
    #[serde(default)]
    pub preauthorized: Vec<String>,
}

impl Default for SudoPolicy {
    fn default() -> Self {
        Self {
            mode: SudoMode::Never,
            preauthorized: Vec::new(),
        }
    }
}

fn default_sudo_mode() -> SudoMode {
    SudoMode::Never
}

/// 判定结果：deny 优先于 grants；无授权即 ask（交人类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionFile {
    pub tier: Tier,
    #[serde(default)]
    pub grants: Vec<Grant>,
    #[serde(default)]
    pub deny: Vec<Deny>,
    #[serde(default)]
    pub sudo_policy: SudoPolicy,
    #[serde(default)]
    pub escalation: String,
    #[serde(default)]
    pub audit: String,
    pub version: String,
}

impl PermissionFile {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.version.trim().is_empty() {
            out.push(Violation::new("version", "权限文件必须带版本"));
        }
        for (i, grant) in self.grants.iter().enumerate() {
            if grant.scope.values.is_empty() {
                out.push(Violation::new(
                    format!("grants[{i}].scope.values"),
                    "授权范围不能为空",
                ));
            }
            if grant.mode == GrantMode::Unattended && grant.quota.is_none() {
                out.push(Violation::new(
                    format!("grants[{i}].quota"),
                    "无人值守授权必须带额度（C.7.2）",
                ));
            }
            if grant.granted_by.trim().is_empty() {
                out.push(Violation::new(
                    format!("grants[{i}].granted_by"),
                    "必须记录授与人",
                ));
            }
        }
        for (i, deny) in self.deny.iter().enumerate() {
            if deny.scope.values.is_empty() {
                out.push(Violation::new(
                    format!("deny[{i}].scope.values"),
                    "拒绝范围不能为空",
                ));
            }
        }
        out
    }

    /// 判定：deny 优先，其次未过期 grant，否则 ask。
    pub fn decide(&self, kind: ScopeKind, target: &str, mode: GrantMode) -> Decision {
        for deny in &self.deny {
            if scope_matches(&deny.scope, kind, target) {
                return Decision::Deny;
            }
        }
        let now = Utc::now();
        for grant in &self.grants {
            let active = grant.expires_at.map(|t| t > now).unwrap_or(true);
            if active && grant.mode == mode && scope_matches(&grant.scope, kind, target) {
                return Decision::Allow;
            }
        }
        Decision::Ask
    }
}

fn scope_matches(scope: &Scope, kind: ScopeKind, target: &str) -> bool {
    if scope.kind != kind {
        return false;
    }
    scope.values.iter().any(|v| {
        if kind == ScopeKind::Paths {
            target == v || target.starts_with(&format!("{}/", v.trim_end_matches('/')))
        } else {
            target == v || v == "*"
        }
    })
}
