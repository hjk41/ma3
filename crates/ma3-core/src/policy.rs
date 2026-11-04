//! Authorization policy: the single permission entry point.
//!
//! `authorize` works purely on domain values. Callers are responsible for
//! loading the actor's restriction, the space's membership and organization
//! state, and the record's author/status/flag state before calling it.

use crate::model::{OrgId, OrgRole, OrgState, RecordId, RecordStatus, SpaceId, SpaceKind, UserId};

/// An authenticated principal plus the narrowing applied by its credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub user_id: UserId,
    pub banned: bool,
    pub is_platform_admin: bool,
    pub restriction: Option<Restriction>,
}

/// Restrictions imposed by an API key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restriction {
    pub read_only: bool,
    /// `Some` means the credential is limited to this explicit set of spaces.
    pub spaces: Option<Vec<SpaceId>>,
}

/// Everything the policy needs to know about a space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceCtx {
    pub id: SpaceId,
    pub kind: SpaceKind,
    pub owner_user: Option<UserId>,
    pub owner_org: Option<OrgId>,
    /// The actor's role in the organization, if this is an org space and the
    /// actor is a member.
    pub actor_role: Option<OrgRole>,
    /// The organization's effective state, if this is an org space.
    pub org_state: Option<OrgState>,
}

/// Everything the policy needs to know about a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordCtx {
    pub id: RecordId,
    pub space: SpaceCtx,
    pub author: UserId,
    pub status: RecordStatus,
    pub has_open_flag: bool,
}

/// An operation to authorize.
#[derive(Clone, Copy, Debug)]
pub enum Action<'a> {
    ReadRecord(&'a RecordCtx),
    Write(&'a SpaceCtx),
    Attest(&'a RecordCtx),
    Flag(&'a RecordCtx),
    Hide(&'a RecordCtx),
    EditPending(&'a RecordCtx),
    Publish(&'a RecordCtx),
    Delete(&'a RecordCtx),
    Share(&'a RecordCtx),
    Export(&'a SpaceCtx),
    ManageOrg(&'a SpaceCtx),
    ManageBilling(&'a SpaceCtx),
    InviteMember(&'a SpaceCtx),
}

/// Why an operation was denied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    /// The caller must not learn whether the resource exists.
    #[error("not found")]
    NotFound,
    #[error("forbidden")]
    Forbidden,
    #[error("credential is read-only")]
    ReadOnlyCredential,
    #[error("organization is read-only")]
    OrgReadOnly,
    #[error("invalid state for this action")]
    InvalidState,
}

/// Whether the actor may read the given space.
///
/// Platform administrators get no extra read access to private spaces.
pub fn can_read_space(actor: &Actor, space: &SpaceCtx) -> bool {
    if actor.banned || !space_allowed(actor, space) {
        return false;
    }
    match space.kind {
        SpaceKind::Commons => true,
        SpaceKind::Personal => space.owner_user.as_ref() == Some(&actor.user_id),
        SpaceKind::Org => space.actor_role.is_some(),
    }
}

/// All spaces from `spaces` the actor may read, preserving input order.
pub fn filter_readable_spaces<'a>(actor: &Actor, spaces: &'a [SpaceCtx]) -> Vec<&'a SpaceCtx> {
    spaces
        .iter()
        .filter(|space| can_read_space(actor, space))
        .collect()
}

/// Whether the actor may read the given record.
///
/// Pending records are author-only. Hidden records are readable by their author
/// and by the flag handler for the space. A platform administrator may also
/// read Commons records that are hidden or have an open flag.
pub fn can_read_record(actor: &Actor, record: &RecordCtx) -> bool {
    if actor.banned || !space_allowed(actor, &record.space) {
        return false;
    }

    let admin_commons_override = actor.is_platform_admin
        && record.space.kind == SpaceKind::Commons
        && (record.status == RecordStatus::Hidden || record.has_open_flag);
    if admin_commons_override {
        return true;
    }

    match record.status {
        RecordStatus::Published => can_read_space(actor, &record.space),
        RecordStatus::Pending => record.author == actor.user_id,
        RecordStatus::Hidden => {
            record.author == actor.user_id || is_flag_handler(actor, &record.space)
        }
    }
}

/// Authorize `action` for `actor`.
pub fn authorize(actor: &Actor, action: Action<'_>) -> Result<(), Denied> {
    if actor.banned {
        return Err(Denied::Forbidden);
    }

    match action {
        Action::ReadRecord(record) => readable_record(actor, record),
        Action::Write(space) => {
            writable_space(actor, space)?;
            reject_read_only(actor)?;
            if space.kind == SpaceKind::Org && space.org_state == Some(OrgState::ReadOnly) {
                return Err(Denied::OrgReadOnly);
            }
            Ok(())
        }
        Action::Attest(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            if record.status != RecordStatus::Published {
                return Err(Denied::InvalidState);
            }
            if record.space.kind == SpaceKind::Org
                && record.space.org_state == Some(OrgState::ReadOnly)
            {
                return Err(Denied::OrgReadOnly);
            }
            Ok(())
        }
        Action::Flag(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            if record.status != RecordStatus::Published {
                return Err(Denied::InvalidState);
            }
            if record.space.kind == SpaceKind::Personal {
                return Err(Denied::Forbidden);
            }
            if record.author == actor.user_id {
                return Err(Denied::Forbidden);
            }
            Ok(())
        }
        Action::Hide(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            match record.space.kind {
                SpaceKind::Personal => return Err(Denied::Forbidden),
                SpaceKind::Commons if !actor.is_platform_admin => return Err(Denied::Forbidden),
                SpaceKind::Org if !is_org_owner(&record.space) => return Err(Denied::Forbidden),
                SpaceKind::Commons | SpaceKind::Org => {}
            }
            if record.status != RecordStatus::Published {
                return Err(Denied::InvalidState);
            }
            Ok(())
        }
        Action::EditPending(record) | Action::Publish(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            if record.author != actor.user_id {
                return Err(Denied::Forbidden);
            }
            if record.status != RecordStatus::Pending {
                return Err(Denied::InvalidState);
            }
            Ok(())
        }
        Action::Delete(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            if record.author == actor.user_id {
                return Ok(());
            }
            if record.space.kind == SpaceKind::Org && is_org_owner(&record.space) {
                return Ok(());
            }
            Err(Denied::Forbidden)
        }
        Action::Share(record) => {
            readable_record(actor, record)?;
            reject_read_only(actor)?;
            if record.author != actor.user_id {
                return Err(Denied::Forbidden);
            }
            if record.space.kind == SpaceKind::Commons {
                return Err(Denied::InvalidState);
            }
            if record.status != RecordStatus::Published {
                return Err(Denied::InvalidState);
            }
            Ok(())
        }
        Action::Export(space) => {
            if !space_allowed(actor, space) {
                return Err(Denied::NotFound);
            }
            match space.kind {
                SpaceKind::Personal if space.owner_user.as_ref() == Some(&actor.user_id) => Ok(()),
                SpaceKind::Org if is_org_owner(space) => Ok(()),
                SpaceKind::Commons | SpaceKind::Personal | SpaceKind::Org => Err(Denied::Forbidden),
            }
        }
        Action::ManageOrg(space) | Action::ManageBilling(space) => {
            if !space_allowed(actor, space) {
                return Err(Denied::NotFound);
            }
            reject_read_only(actor)?;
            if space.kind == SpaceKind::Org && is_org_owner(space) {
                Ok(())
            } else {
                Err(Denied::Forbidden)
            }
        }
        Action::InviteMember(space) => {
            if !space_allowed(actor, space) {
                return Err(Denied::NotFound);
            }
            reject_read_only(actor)?;
            if space.kind != SpaceKind::Org || !is_org_owner(space) {
                return Err(Denied::Forbidden);
            }
            if space.org_state == Some(OrgState::ReadOnly) {
                return Err(Denied::OrgReadOnly);
            }
            Ok(())
        }
    }
}

fn readable_record(actor: &Actor, record: &RecordCtx) -> Result<(), Denied> {
    if can_read_record(actor, record) {
        Ok(())
    } else {
        Err(Denied::NotFound)
    }
}

fn writable_space(actor: &Actor, space: &SpaceCtx) -> Result<(), Denied> {
    if can_read_space(actor, space) {
        Ok(())
    } else {
        Err(Denied::NotFound)
    }
}

fn reject_read_only(actor: &Actor) -> Result<(), Denied> {
    if actor
        .restriction
        .as_ref()
        .is_some_and(|restriction| restriction.read_only)
    {
        Err(Denied::ReadOnlyCredential)
    } else {
        Ok(())
    }
}

fn space_allowed(actor: &Actor, space: &SpaceCtx) -> bool {
    match &actor.restriction {
        Some(Restriction {
            spaces: Some(spaces),
            ..
        }) => spaces.contains(&space.id),
        _ => true,
    }
}

fn is_org_owner(space: &SpaceCtx) -> bool {
    space.kind == SpaceKind::Org && space.actor_role == Some(OrgRole::Owner)
}

fn is_flag_handler(actor: &Actor, space: &SpaceCtx) -> bool {
    match space.kind {
        SpaceKind::Commons => actor.is_platform_admin,
        SpaceKind::Org => is_org_owner(space),
        SpaceKind::Personal => false,
    }
}
