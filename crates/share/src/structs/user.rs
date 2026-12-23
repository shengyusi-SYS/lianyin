use serde::{Deserialize, Serialize};

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct UserMeta {}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct UserDetail {}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct UserPrivate {}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct User {
    pub meta: UserMeta,
    pub detail: UserDetail,
    pub private: UserPrivate,
}
