//! Code for `advanced/event-versioning.md`.

use serde::{Deserialize, Serialize};
use sourcery::{Aggregate, Apply, Create, DomainEvent};

// ANCHOR: default
#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.invited")]
pub struct UserInvited {
    pub email: String,
    #[serde(default)]
    pub team: Option<String>, // new
}
// ANCHOR_END: default

// ANCHOR: versions
#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.registered")]
pub struct UserRegisteredV1 {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.registered.v2")]
pub struct UserRegistered {
    pub first_name: String,
    pub last_name: String,
}

impl From<&UserRegisteredV1> for UserRegistered {
    fn from(old: &UserRegisteredV1) -> Self {
        let (first, last) = old.name.split_once(' ').unwrap_or((&old.name, ""));
        Self {
            first_name: first.to_string(),
            last_name: last.to_string(),
        }
    }
}
// ANCHOR_END: versions

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "user.nickname-changed")]
pub struct NicknameChanged {
    pub nickname: String,
}

// ANCHOR: aggregate
#[derive(Aggregate)]
#[aggregate(
    kind = "user",
    id = String,
    create(UserRegisteredV1, UserRegistered),
    events(NicknameChanged)
)]
pub struct User {
    pub first_name: String,
}

impl Create<UserRegisteredV1> for User {
    fn create(event: &UserRegisteredV1) -> Self {
        Self::create(&UserRegistered::from(event))
    }
}
// ANCHOR_END: aggregate

impl Create<UserRegistered> for User {
    fn create(event: &UserRegistered) -> Self {
        Self {
            first_name: event.first_name.clone(),
        }
    }
}

// ANCHOR: ignore
impl Apply<NicknameChanged> for User {
    // No longer used, but old streams still have it.
    fn apply(&mut self, _event: &NicknameChanged) {}
}
// ANCHOR_END: ignore

// ANCHOR: test
#[test]
fn reads_old_invitations() -> serde_json::Result<()> {
    let old = r#"{"email": "ada@example.com"}"#;
    let event: UserInvited = serde_json::from_str(old)?;
    assert_eq!(event.team, None);
    Ok(())
}
// ANCHOR_END: test

#[test]
fn converts_old_registrations() {
    let name = "Ada Lovelace".to_string();
    let mut user = User::create(&UserRegisteredV1 { name });
    let nickname = "Countess".to_string();
    user.apply(&NicknameChanged { nickname });
    assert_eq!(user.first_name, "Ada");
}
