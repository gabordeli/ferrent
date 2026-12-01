//! Editing `[[auth.user]]` entries in the configuration document.
//!
//! The daemon keeps user changes in the TOML document itself, so comments
//! survive and every change lands through the same validated `ConfigStore`
//! path as `SetConfig`. Tokens and passwords leave this module only as hashes;
//! the plaintext token is returned once, to the caller that issued it.

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::auth::{Role, User, hash_password, hash_token, random_token};

/// One user-management change.
#[derive(Debug, Clone, Copy)]
pub enum Change<'a> {
    /// A new user; a token is always issued, the password is optional.
    Create {
        name: &'a str,
        role: Role,
        password: Option<&'a str>,
    },
    Password {
        name: &'a str,
        password: &'a str,
    },
    Role {
        name: &'a str,
        role: Role,
    },
    /// Replaces the user's token; the old one stops working on reload.
    Token {
        name: &'a str,
    },
    Delete {
        name: &'a str,
    },
}

/// The new document, and the plaintext token when the change issued one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub token: Option<String>,
}

/// Applies `change` to the document text.
pub fn apply(text: &str, change: Change<'_>) -> Result<Outcome, String> {
    let mut document: DocumentMut = text
        .parse()
        .map_err(|error| format!("invalid TOML: {error}"))?;
    let mut issued = None;
    match change {
        Change::Create {
            name,
            role,
            password,
        } => {
            let users = users_mut(&mut document)?;
            if users.iter().any(|user| same_name(user, name)) {
                return Err(format!("user {name:?} already exists"));
            }
            let token = random_token();
            let mut table = Table::new();
            table["name"] = value(name);
            table["role"] = value(role.as_str());
            table["token_sha256"] = value(hash_token(&token));
            if let Some(password) = password.filter(|password| !password.is_empty()) {
                table["password_hash"] = value(hash_password(password)?);
            }
            users.push(table);
            issued = Some(token);
        }
        Change::Password { name, password } => {
            if password.is_empty() {
                return Err("the password must not be empty".to_owned());
            }
            let table = user_mut(&mut document, name)?;
            table["password_hash"] = value(hash_password(password)?);
        }
        Change::Role { name, role } => {
            let table = user_mut(&mut document, name)?;
            table["role"] = value(role.as_str());
        }
        Change::Token { name } => {
            let token = random_token();
            let table = user_mut(&mut document, name)?;
            table["token_sha256"] = value(hash_token(&token));
            issued = Some(token);
        }
        Change::Delete { name } => {
            let users = users_mut(&mut document)?;
            let before = users.len();
            users.retain(|user| !same_name(user, name));
            if users.len() == before {
                return Err(format!("no such user: {name:?}"));
            }
        }
    }
    Ok(Outcome {
        text: document.to_string(),
        token: issued,
    })
}

/// The configured users of a document (validation happens in `FileConfig`).
#[must_use]
pub fn users(text: &str) -> Vec<User> {
    text.parse::<DocumentMut>()
        .ok()
        .and_then(|document| {
            document
                .get("auth")?
                .get("user")?
                .as_array_of_tables()
                .cloned()
        })
        .map(|users| {
            users
                .iter()
                .filter_map(|table| {
                    Some(User {
                        name: table.get("name")?.as_str()?.to_owned(),
                        role: table.get("role")?.as_str()?.parse().ok()?,
                        token_sha256: table
                            .get("token_sha256")
                            .and_then(Item::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        password_hash: table
                            .get("password_hash")
                            .and_then(Item::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn users_mut(document: &mut DocumentMut) -> Result<&mut ArrayOfTables, String> {
    if !document.contains_key("auth") {
        let mut table = Table::new();
        // Only `[[auth.user]]` is printed until another auth key lands.
        table.set_implicit(true);
        document["auth"] = Item::Table(table);
    }
    let auth = document["auth"]
        .as_table_mut()
        .ok_or_else(|| "auth must be a table".to_owned())?;
    if !auth.contains_key("user") {
        auth["user"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    auth["user"]
        .as_array_of_tables_mut()
        .ok_or_else(|| "auth.user must be an array of tables ([[auth.user]])".to_owned())
}

fn user_mut<'a>(document: &'a mut DocumentMut, name: &str) -> Result<&'a mut Table, String> {
    let users = users_mut(document)?;
    for index in 0..users.len() {
        if users
            .get(index)
            .is_some_and(|table| table.get("name").and_then(Item::as_str) == Some(name))
        {
            return users
                .get_mut(index)
                .ok_or_else(|| format!("no such user: {name:?}"));
        }
    }
    Err(format!("no such user: {name:?}"))
}

fn same_name(table: &Table, name: &str) -> bool {
    table.get("name").and_then(Item::as_str) == Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "# keep this comment\nbind = \"127.0.0.1:50051\"\n";

    #[test]
    fn a_created_user_keeps_the_comments_and_gets_a_hashed_token() {
        let outcome = apply(
            DOC,
            Change::Create {
                name: "phone",
                role: Role::Viewer,
                password: None,
            },
        )
        .expect("create");
        assert!(outcome.text.contains("# keep this comment"));
        assert!(outcome.text.contains("[[auth.user]]"));
        assert!(outcome.text.contains("role = \"viewer\""));
        let token = outcome.token.expect("a token is issued once");
        assert!(outcome.text.contains(&hash_token(&token)));
        assert!(!outcome.text.contains(&token), "only the hash is stored");
        let users = users(&outcome.text);
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].role, Role::Viewer);
    }

    #[test]
    fn a_second_user_is_appended_and_a_duplicate_is_refused() {
        let first = apply(
            DOC,
            Change::Create {
                name: "phone",
                role: Role::Viewer,
                password: None,
            },
        )
        .expect("create");
        let second = apply(
            &first.text,
            Change::Create {
                name: "laptop",
                role: Role::Operator,
                password: Some("hunter2"),
            },
        )
        .expect("create");
        assert_eq!(users(&second.text).len(), 2);
        assert!(users(&second.text)[1].password_hash.starts_with("$argon2"));
        assert!(
            apply(
                &second.text,
                Change::Create {
                    name: "phone",
                    role: Role::Admin,
                    password: None,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn a_role_change_password_and_token_rotation_touch_one_user() {
        let created = apply(
            DOC,
            Change::Create {
                name: "phone",
                role: Role::Viewer,
                password: None,
            },
        )
        .expect("create");
        let old_hash = users(&created.text)[0].token_sha256.clone();

        let promoted = apply(
            &created.text,
            Change::Role {
                name: "phone",
                role: Role::Operator,
            },
        )
        .expect("role");
        assert_eq!(users(&promoted.text)[0].role, Role::Operator);

        let with_password = apply(
            &promoted.text,
            Change::Password {
                name: "phone",
                password: "hunter2",
            },
        )
        .expect("password");
        assert!(
            users(&with_password.text)[0]
                .password_hash
                .starts_with("$argon2")
        );

        let rotated = apply(&with_password.text, Change::Token { name: "phone" }).expect("rotate");
        assert_ne!(users(&rotated.text)[0].token_sha256, old_hash);
        assert!(rotated.token.is_some());
    }

    #[test]
    fn a_missing_user_is_an_error_and_delete_removes_the_entry() {
        assert!(apply(DOC, Change::Token { name: "ghost" }).is_err());
        let created = apply(
            DOC,
            Change::Create {
                name: "phone",
                role: Role::Viewer,
                password: None,
            },
        )
        .expect("create");
        let deleted = apply(&created.text, Change::Delete { name: "phone" }).expect("delete");
        assert!(users(&deleted.text).is_empty());
        assert!(apply(&deleted.text, Change::Delete { name: "phone" }).is_err());
    }

    #[test]
    fn an_existing_auth_table_is_reused() {
        let doc = "[auth]\nsession_ttl_secs = 60\n";
        let outcome = apply(
            doc,
            Change::Create {
                name: "phone",
                role: Role::Admin,
                password: None,
            },
        )
        .expect("create");
        assert!(outcome.text.contains("session_ttl_secs = 60"));
        assert_eq!(
            outcome
                .text
                .parse::<DocumentMut>()
                .expect("toml")
                .get("auth")
                .and_then(|auth| auth.get("session_ttl_secs"))
                .and_then(Item::as_integer),
            Some(60)
        );
    }
}
