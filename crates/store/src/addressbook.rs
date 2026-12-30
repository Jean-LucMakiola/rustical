use crate::synctoken::format_synctoken;
use chrono::NaiveDateTime;
use serde::Serialize;

// `Debug` ends up in the log: nothing that people write
#[derive(derive_more::Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Addressbook {
    pub id: String,
    pub principal: String,
    #[debug(skip)]
    pub displayname: Option<String>,
    #[debug(skip)]
    pub description: Option<String>,
    pub deleted_at: Option<NaiveDateTime>,
    pub synctoken: i64,
    pub push_topic: String,
}

impl Addressbook {
    #[must_use]
    pub fn format_synctoken(&self) -> String {
        format_synctoken(self.synctoken)
    }
}
