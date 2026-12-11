//! 存储层错误。

use dendro_proto::Violation;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("json 错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{what} 未通过契约校验: {details}")]
    Invalid { what: String, details: String },
    #[error("未找到: {0}")]
    NotFound(String),
    #[error("冲突: {0}")]
    Conflict(String),
    #[error("容量已满: {0}")]
    Capacity(String),
    #[error("非法状态迁移: {0}")]
    IllegalTransition(String),
}

impl StoreError {
    pub(crate) fn invalid(what: impl Into<String>, violations: Vec<Violation>) -> Self {
        Self::Invalid {
            what: what.into(),
            details: violations
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;
