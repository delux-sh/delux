use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const GROUP_LIMIT: usize = 256;
const MEMBERSHIP_LIMIT: usize = 4096;
const NAME_LIMIT: usize = 128;
const KEY_LIMIT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionKey {
    pub worker: String,
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    #[serde(default)]
    pub enabled: bool,
    pub groups: Vec<Group>,
    pub memberships: BTreeMap<String, BTreeMap<String, GroupId>>,
    pub collapsed: BTreeSet<GroupId>,
    #[serde(
        rename = "layout",
        default,
        skip_serializing,
        deserialize_with = "deserialize_legacy_field"
    )]
    _legacy_layout: (),
    #[serde(
        rename = "ungrouped_collapsed",
        default,
        skip_serializing,
        deserialize_with = "deserialize_legacy_field"
    )]
    _legacy_ungrouped_collapsed: (),
    next_id: u64,
}

fn deserialize_legacy_field<'de, D>(deserializer: D) -> Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| ())
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            enabled: false,
            groups: Vec::new(),
            memberships: BTreeMap::new(),
            collapsed: BTreeSet::new(),
            _legacy_layout: (),
            _legacy_ungrouped_collapsed: (),
            next_id: 1,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Change<'a> {
    SetEnabled(bool),
    Create {
        name: &'a str,
        sessions: &'a [SessionKey],
    },
    Rename {
        id: GroupId,
        name: &'a str,
    },
    Delete(GroupId),
    Assign {
        sessions: &'a [SessionKey],
        group: Option<GroupId>,
    },
    ToggleCollapsed(GroupId),
    /// Follows a confirmed session rename, even while Groups is disabled.
    /// The renamed session's membership replaces any stale one for its new name.
    RenameSession {
        worker: &'a str,
        from: &'a str,
        to: &'a str,
    },
}

impl Catalog {
    pub fn group_for(&self, worker: &str, session: &str) -> Option<GroupId> {
        self.memberships.get(worker)?.get(session).copied()
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn apply(&mut self, change: Change<'_>) -> Result<(), String> {
        match change {
            Change::SetEnabled(enabled) => {
                self.enabled = enabled;
                return Ok(());
            }
            Change::RenameSession { worker, from, to } => {
                validate_key(worker)?;
                validate_key(to)?;
                let group = self.group_for(worker, from);
                let key = |session: &str| SessionKey {
                    worker: worker.to_owned(),
                    session: session.to_owned(),
                };
                self.assign(&[key(from)], None);
                self.assign(&[key(to)], group);
                return Ok(());
            }
            _ => {}
        }
        if !self.enabled {
            return Err("Groups are disabled. Enable Groups in F2 Settings.".into());
        }
        match change {
            Change::SetEnabled(_) | Change::RenameSession { .. } => unreachable!(),
            Change::Create { name, sessions } => {
                let name = self.available_name(name, None)?;
                if self.groups.len() >= GROUP_LIMIT {
                    return Err(format!("At most {GROUP_LIMIT} groups are allowed"));
                }
                let next_id = self.next_id.checked_add(1).ok_or("Group IDs exhausted")?;
                self.validate_assignment(sessions, true)?;
                let id = GroupId(self.next_id);
                self.groups.push(Group {
                    id,
                    name: name.to_owned(),
                });
                self.next_id = next_id;
                self.assign(sessions, Some(id));
            }
            Change::Rename { id, name } => {
                self.require_group(id)?;
                let name = self.available_name(name, Some(id))?;
                if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
                    name.clone_into(&mut group.name);
                }
            }
            Change::Delete(id) => {
                self.require_group(id)?;
                self.groups.retain(|group| group.id != id);
                self.memberships.retain(|_, sessions| {
                    sessions.retain(|_, group| *group != id);
                    !sessions.is_empty()
                });
                self.collapsed.remove(&id);
            }
            Change::Assign { sessions, group } => {
                if let Some(id) = group {
                    self.require_group(id)?;
                }
                self.validate_assignment(sessions, group.is_some())?;
                self.assign(sessions, group);
            }
            Change::ToggleCollapsed(id) => {
                self.require_group(id)?;
                if !self.collapsed.remove(&id) {
                    self.collapsed.insert(id);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.groups.len() > GROUP_LIMIT || self.next_id == 0 {
            return Err("Invalid group count or next group ID".into());
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for group in &self.groups {
            let name = validate_name(&group.name)?;
            if name != group.name
                || !names.insert(caseless::default_case_fold_str(name))
                || group.id.0 == 0
                || group.id.0 >= self.next_id
                || !ids.insert(group.id)
            {
                return Err("Duplicate or invalid group name or ID".into());
            }
        }
        let mut count = 0;
        for (worker, sessions) in &self.memberships {
            validate_key(worker)?;
            if sessions.is_empty() {
                return Err("Empty computer membership map".into());
            }
            count += sessions.len();
            if count > MEMBERSHIP_LIMIT {
                return Err(format!(
                    "At most {MEMBERSHIP_LIMIT} group memberships are allowed"
                ));
            }
            for (session, id) in sessions {
                validate_key(session)?;
                if !ids.contains(id) {
                    return Err("Session refers to an unknown group".into());
                }
            }
        }
        if !self.collapsed.is_subset(&ids) {
            return Err("Collapsed state refers to an unknown group".into());
        }
        Ok(())
    }

    fn require_group(&self, id: GroupId) -> Result<(), String> {
        self.group(id)
            .map(|_| ())
            .ok_or_else(|| "Group no longer exists".to_owned())
    }

    fn available_name<'a>(
        &self,
        name: &'a str,
        except: Option<GroupId>,
    ) -> Result<&'a str, String> {
        let name = validate_name(name)?;
        let folded = caseless::default_case_fold_str(name);
        if self.groups.iter().any(|group| {
            Some(group.id) != except && caseless::default_case_fold_str(&group.name) == folded
        }) {
            return Err("A group with that name already exists".into());
        }
        Ok(name)
    }

    fn validate_assignment(&self, sessions: &[SessionKey], adding: bool) -> Result<(), String> {
        if sessions.len() > MEMBERSHIP_LIMIT {
            return Err(format!(
                "Select at most {MEMBERSHIP_LIMIT} sessions at once"
            ));
        }
        let mut new_keys = BTreeSet::new();
        for key in sessions {
            validate_key(&key.worker)?;
            validate_key(&key.session)?;
            if adding && self.group_for(&key.worker, &key.session).is_none() {
                new_keys.insert((&key.worker, &key.session));
            }
        }
        if adding
            && self.memberships.values().map(BTreeMap::len).sum::<usize>() + new_keys.len()
                > MEMBERSHIP_LIMIT
        {
            return Err(format!(
                "At most {MEMBERSHIP_LIMIT} group memberships are allowed"
            ));
        }
        Ok(())
    }

    fn assign(&mut self, sessions: &[SessionKey], group: Option<GroupId>) {
        for key in sessions {
            if let Some(id) = group {
                if self.group_for(&key.worker, &key.session) == Some(id) {
                    continue;
                }
                if let Some(entries) = self.memberships.get_mut(&key.worker) {
                    if let Some(existing) = entries.get_mut(&key.session) {
                        *existing = id;
                    } else {
                        entries.insert(key.session.clone(), id);
                    }
                } else {
                    self.memberships.insert(
                        key.worker.clone(),
                        BTreeMap::from([(key.session.clone(), id)]),
                    );
                }
            } else if let Some(entries) = self.memberships.get_mut(&key.worker) {
                entries.remove(&key.session);
                if entries.is_empty() {
                    self.memberships.remove(&key.worker);
                }
            }
        }
    }
}

fn validate_name(name: &str) -> Result<&str, String> {
    if name.len() > NAME_LIMIT || name.chars().any(char::is_control) {
        return Err(format!(
            "Group names must be at most {NAME_LIMIT} bytes and contain no controls"
        ));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("Group name cannot be empty".into());
    }
    if caseless::default_case_fold_str(name) == "ungrouped" {
        return Err("Ungrouped is reserved for sessions without a group".into());
    }
    Ok(name)
}

fn validate_key(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > KEY_LIMIT || value.chars().any(char::is_control) {
        return Err(format!(
            "Computer and session keys must be nonempty, at most {KEY_LIMIT} bytes, and contain no controls"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(worker: &str, session: &str) -> SessionKey {
        SessionKey {
            worker: worker.into(),
            session: session.into(),
        }
    }

    #[test]
    fn cross_computer_membership_survives_rename_and_delete_never_reuses_ids() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        let sessions = [key("laptop", "work"), key("server", "work")];
        catalog
            .apply(Change::Create {
                name: "Project",
                sessions: &sessions,
            })
            .unwrap();
        let first = catalog.groups[0].id;
        assert_eq!(catalog.group_for("laptop", "work"), Some(first));
        assert_eq!(catalog.group_for("server", "work"), Some(first));
        catalog.apply(Change::ToggleCollapsed(first)).unwrap();
        catalog
            .apply(Change::Rename {
                id: first,
                name: "Renamed",
            })
            .unwrap();
        assert_eq!(catalog.group(first).unwrap().name, "Renamed");
        assert_eq!(catalog.group_for("server", "work"), Some(first));
        assert!(catalog.collapsed.contains(&first));
        catalog
            .apply(Change::Create {
                name: "Other",
                sessions: &sessions[..1],
            })
            .unwrap();
        let second = catalog.groups[1].id;
        assert_eq!(catalog.group_for("laptop", "work"), Some(second));
        assert_eq!(catalog.group_for("server", "work"), Some(first));
        catalog.apply(Change::Delete(first)).unwrap();
        assert!(catalog.group(first).is_none());
        assert!(!catalog.collapsed.contains(&first));
        assert_eq!(catalog.group_for("server", "work"), None);
        assert_eq!(catalog.group_for("laptop", "work"), Some(second));
        catalog.apply(Change::Delete(second)).unwrap();
        assert!(catalog.memberships.is_empty());
        catalog
            .apply(Change::Create {
                name: "Project",
                sessions: &[],
            })
            .unwrap();
        assert!(catalog.groups[0].id > second);
    }

    #[test]
    fn session_rename_moves_membership_even_while_disabled() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        let sessions = [
            key("laptop", "old"),
            key("laptop", "stale"),
            key("server", "old"),
        ];
        catalog
            .apply(Change::Create {
                name: "Project",
                sessions: &sessions[..1],
            })
            .unwrap();
        let project = catalog.groups[0].id;
        catalog
            .apply(Change::Create {
                name: "Other",
                sessions: &sessions[1..],
            })
            .unwrap();
        let other = catalog.groups[1].id;
        catalog.apply(Change::ToggleCollapsed(project)).unwrap();
        catalog.apply(Change::SetEnabled(false)).unwrap();
        let rename = |from, to| Change::RenameSession {
            worker: "laptop",
            from,
            to,
        };
        // The renamed session's group wins over a stale membership for its new name.
        catalog.apply(rename("old", "stale")).unwrap();
        assert_eq!(catalog.group_for("laptop", "old"), None);
        assert_eq!(catalog.group_for("laptop", "stale"), Some(project));
        assert_eq!(catalog.group_for("server", "old"), Some(other));
        assert!(catalog.collapsed.contains(&project));
        assert!(!catalog.enabled);
        // An ungrouped session clears a stale membership for its new name.
        catalog.apply(rename("missing", "stale")).unwrap();
        assert_eq!(catalog.memberships.get("laptop"), None);
        assert_eq!(catalog.group_for("server", "old"), Some(other));
        assert!(catalog.apply(rename("missing", "bad\nname")).is_err());
        catalog.validate().unwrap();
    }

    #[test]
    fn assignments_deduplicate_shortcuts_and_ungroup_only_selected_sessions() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        catalog
            .apply(Change::Create {
                name: "One",
                sessions: &[],
            })
            .unwrap();
        let id = catalog.groups[0].id;
        let sessions = [key("a", "main"), key("a", "main"), key("b", "main")];
        catalog
            .apply(Change::Assign {
                sessions: &sessions,
                group: Some(id),
            })
            .unwrap();
        assert_eq!(catalog.memberships["a"].len(), 1);
        catalog
            .apply(Change::Assign {
                sessions: &sessions[..2],
                group: None,
            })
            .unwrap();
        assert_eq!(catalog.group_for("a", "main"), None);
        assert_eq!(catalog.group_for("b", "main"), Some(id));
        catalog
            .apply(Change::Assign {
                sessions: &sessions[..2],
                group: None,
            })
            .unwrap();
        assert_eq!(catalog.group_for("b", "main"), Some(id));
    }

    #[test]
    fn invalid_mutations_are_atomic_and_names_use_unicode_case_folding() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        catalog
            .apply(Change::Create {
                name: "Straße",
                sessions: &[key("a", "main")],
            })
            .unwrap();
        let before = catalog.clone();
        for name in [
            "",
            "  ",
            "Ungrouped",
            "UNGROUPED",
            "STRASSE",
            "bad\nname",
            "\u{1b}red",
        ] {
            assert!(
                catalog
                    .apply(Change::Create {
                        name,
                        sessions: &[]
                    })
                    .is_err()
            );
            assert_eq!(catalog, before);
        }
        assert!(
            catalog
                .apply(Change::Create {
                    name: &"x".repeat(NAME_LIMIT + 1),
                    sessions: &[]
                })
                .is_err()
        );
        let missing = GroupId(99);
        let invalid_sessions = [key("a", "new"), key("", "invalid")];
        for change in [
            Change::Rename {
                id: missing,
                name: "New",
            },
            Change::Delete(missing),
            Change::ToggleCollapsed(missing),
            Change::Assign {
                sessions: &[],
                group: Some(missing),
            },
            Change::Create {
                name: "New",
                sessions: &invalid_sessions,
            },
            Change::Assign {
                sessions: &invalid_sessions,
                group: Some(before.groups[0].id),
            },
        ] {
            assert!(catalog.apply(change).is_err());
            assert_eq!(catalog, before);
        }
        catalog
            .apply(Change::Rename {
                id: before.groups[0].id,
                name: " STRASSE ",
            })
            .unwrap();
        assert_eq!(catalog.groups[0].name, "STRASSE");
    }

    #[test]
    fn membership_capacity_allows_reassignment_but_rejects_partial_bulk_additions() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        let sessions: Vec<_> = (0..MEMBERSHIP_LIMIT)
            .map(|n| key("a", &n.to_string()))
            .collect();
        catalog
            .apply(Change::Create {
                name: "Full",
                sessions: &sessions,
            })
            .unwrap();
        let first = catalog.groups[0].id;
        catalog
            .apply(Change::Create {
                name: "Other",
                sessions: &[],
            })
            .unwrap();
        let second = catalog.groups[1].id;
        catalog
            .apply(Change::Assign {
                sessions: &sessions[..1],
                group: Some(second),
            })
            .unwrap();
        let before = catalog.clone();
        assert!(
            catalog
                .apply(Change::Assign {
                    sessions: &[sessions[0].clone(), key("a", "extra")],
                    group: Some(first),
                })
                .is_err()
        );
        assert_eq!(catalog, before);
        catalog
            .apply(Change::Assign {
                sessions: &sessions[..1],
                group: None,
            })
            .unwrap();
        catalog
            .apply(Change::Assign {
                sessions: &[key("a", "extra")],
                group: Some(first),
            })
            .unwrap();
        assert_eq!(catalog.group_for("a", "extra"), Some(first));
    }

    #[test]
    fn group_capacity_and_id_exhaustion_fail_without_mutation() {
        let mut catalog = Catalog::default();
        catalog.apply(Change::SetEnabled(true)).unwrap();
        for index in 0..GROUP_LIMIT {
            catalog
                .apply(Change::Create {
                    name: &format!("Group {index}"),
                    sessions: &[],
                })
                .unwrap();
        }
        let before = catalog.clone();
        assert!(
            catalog
                .apply(Change::Create {
                    name: "Extra",
                    sessions: &[]
                })
                .is_err()
        );
        assert_eq!(catalog, before);
        catalog.apply(Change::Delete(catalog.groups[0].id)).unwrap();
        catalog
            .apply(Change::Create {
                name: "Replacement",
                sessions: &[],
            })
            .unwrap();
        let mut exhausted: Catalog = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "groups": [], "memberships": {}, "collapsed": [], "next_id": u64::MAX,
        }))
        .unwrap();
        let before = exhausted.clone();
        assert!(
            exhausted
                .apply(Change::Create {
                    name: "Last",
                    sessions: &[]
                })
                .is_err()
        );
        assert_eq!(exhausted, before);
    }
}
