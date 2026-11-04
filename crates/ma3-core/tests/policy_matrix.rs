//! Exhaustive authorization matrix: every actor kind × space × status × action.
//!
//! The expected result is derived from an independent decision table in
//! [`expected`], so a regression in `authorize` fails with a readable case.

use ma3_core::model::{
    OrgId, OrgRole, OrgState, RecordId, RecordStatus, SpaceId, SpaceKind, UserId,
};
use ma3_core::policy::{
    Action, Actor, Denied, RecordCtx, Restriction, SpaceCtx, can_read_record, can_read_space,
    filter_readable_spaces,
};

const AUTHOR: &str = "u_author";
const OWNER: &str = "u_owner";
const MEMBER: &str = "u_member";
const OTHER: &str = "u_other";
const ADMIN: &str = "u_admin";
const COMMONS_ID: &str = "commons";
const PERSONAL_ID: &str = "sp_personal_author";
const ORG_ID: &str = "sp_org";
const ORG: &str = "org_1";

const OK: Result<(), Denied> = Ok(());
const NF: Result<(), Denied> = Err(Denied::NotFound);
const FB: Result<(), Denied> = Err(Denied::Forbidden);
const RO: Result<(), Denied> = Err(Denied::ReadOnlyCredential);
const OR: Result<(), Denied> = Err(Denied::OrgReadOnly);
const IS: Result<(), Denied> = Err(Denied::InvalidState);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActorKind {
    Author,
    Other,
    Owner,
    Member,
    Admin,
    Banned,
    ReadOnly,
    RestrictCommons,
    RestrictPersonal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpaceKindCase {
    Commons,
    Personal,
    OrgActive,
    OrgReadOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Read,
    Write,
    Attest,
    Flag,
    Hide,
    Edit,
    Publish,
    Delete,
    Share,
    Export,
    ManageOrg,
    ManageBilling,
    Invite,
}

const ACTOR_KINDS: [ActorKind; 9] = [
    ActorKind::Author,
    ActorKind::Other,
    ActorKind::Owner,
    ActorKind::Member,
    ActorKind::Admin,
    ActorKind::Banned,
    ActorKind::ReadOnly,
    ActorKind::RestrictCommons,
    ActorKind::RestrictPersonal,
];

const SPACE_KINDS: [SpaceKindCase; 4] = [
    SpaceKindCase::Commons,
    SpaceKindCase::Personal,
    SpaceKindCase::OrgActive,
    SpaceKindCase::OrgReadOnly,
];

const STATUSES: [RecordStatus; 3] = [
    RecordStatus::Pending,
    RecordStatus::Published,
    RecordStatus::Hidden,
];

const ACTIONS: [Act; 13] = [
    Act::Read,
    Act::Write,
    Act::Attest,
    Act::Flag,
    Act::Hide,
    Act::Edit,
    Act::Publish,
    Act::Delete,
    Act::Share,
    Act::Export,
    Act::ManageOrg,
    Act::ManageBilling,
    Act::Invite,
];

fn user(kind: ActorKind) -> &'static str {
    match kind {
        ActorKind::Author
        | ActorKind::Banned
        | ActorKind::ReadOnly
        | ActorKind::RestrictCommons
        | ActorKind::RestrictPersonal => AUTHOR,
        ActorKind::Other => OTHER,
        ActorKind::Owner => OWNER,
        ActorKind::Member => MEMBER,
        ActorKind::Admin => ADMIN,
    }
}

fn role(kind: ActorKind, space: SpaceKindCase) -> Option<OrgRole> {
    if !matches!(space, SpaceKindCase::OrgActive | SpaceKindCase::OrgReadOnly) {
        return None;
    }
    match kind {
        ActorKind::Owner => Some(OrgRole::Owner),
        ActorKind::Author
        | ActorKind::Member
        | ActorKind::ReadOnly
        | ActorKind::RestrictCommons
        | ActorKind::RestrictPersonal => Some(OrgRole::Member),
        ActorKind::Other | ActorKind::Admin | ActorKind::Banned => None,
    }
}

fn actor(kind: ActorKind) -> Actor {
    let restriction = match kind {
        ActorKind::ReadOnly => Some(Restriction {
            read_only: true,
            spaces: None,
        }),
        ActorKind::RestrictCommons => Some(Restriction {
            read_only: false,
            spaces: Some(vec![SpaceId::new(COMMONS_ID)]),
        }),
        ActorKind::RestrictPersonal => Some(Restriction {
            read_only: false,
            spaces: Some(vec![SpaceId::new(PERSONAL_ID)]),
        }),
        _ => None,
    };
    Actor {
        user_id: UserId::new(user(kind)),
        banned: kind == ActorKind::Banned,
        is_platform_admin: kind == ActorKind::Admin,
        restriction,
    }
}

fn space(kind: ActorKind, space: SpaceKindCase) -> SpaceCtx {
    let (id, space_kind, owner_user, owner_org, org_state) = match space {
        SpaceKindCase::Commons => (COMMONS_ID, SpaceKind::Commons, None, None, None),
        SpaceKindCase::Personal => (
            PERSONAL_ID,
            SpaceKind::Personal,
            Some(UserId::new(AUTHOR)),
            None,
            None,
        ),
        SpaceKindCase::OrgActive => (
            ORG_ID,
            SpaceKind::Org,
            None,
            Some(OrgId::new(ORG)),
            Some(OrgState::Active),
        ),
        SpaceKindCase::OrgReadOnly => (
            ORG_ID,
            SpaceKind::Org,
            None,
            Some(OrgId::new(ORG)),
            Some(OrgState::ReadOnly),
        ),
    };
    SpaceCtx {
        id: SpaceId::new(id),
        kind: space_kind,
        owner_user,
        owner_org,
        actor_role: role(kind, space),
        org_state,
    }
}

fn record(
    kind: ActorKind,
    space_kind: SpaceKindCase,
    status: RecordStatus,
    has_open_flag: bool,
) -> RecordCtx {
    RecordCtx {
        id: RecordId::new("vk_record"),
        space: space(kind, space_kind),
        author: UserId::new(AUTHOR),
        status,
        has_open_flag,
    }
}

fn run(
    kind: ActorKind,
    space_kind: SpaceKindCase,
    status: RecordStatus,
    action: Act,
    has_open_flag: bool,
) -> Result<(), Denied> {
    let actor = actor(kind);
    let space = space(kind, space_kind);
    let record = record(kind, space_kind, status, has_open_flag);
    let action = match action {
        Act::Read => Action::ReadRecord(&record),
        Act::Write => Action::Write(&space),
        Act::Attest => Action::Attest(&record),
        Act::Flag => Action::Flag(&record),
        Act::Hide => Action::Hide(&record),
        Act::Edit => Action::EditPending(&record),
        Act::Publish => Action::Publish(&record),
        Act::Delete => Action::Delete(&record),
        Act::Share => Action::Share(&record),
        Act::Export => Action::Export(&space),
        Act::ManageOrg => Action::ManageOrg(&space),
        Act::ManageBilling => Action::ManageBilling(&space),
        Act::Invite => Action::InviteMember(&space),
    };
    ma3_core::policy::authorize(&actor, action)
}

fn allowed_space(kind: ActorKind, space: SpaceKindCase) -> bool {
    match kind {
        ActorKind::RestrictCommons => space == SpaceKindCase::Commons,
        ActorKind::RestrictPersonal => space == SpaceKindCase::Personal,
        _ => true,
    }
}

fn base_space_readable(kind: ActorKind, space: SpaceKindCase) -> bool {
    if kind == ActorKind::Banned || !allowed_space(kind, space) {
        return false;
    }
    match space {
        SpaceKindCase::Commons => true,
        SpaceKindCase::Personal => user(kind) == AUTHOR,
        SpaceKindCase::OrgActive | SpaceKindCase::OrgReadOnly => role(kind, space).is_some(),
    }
}

fn base_record_readable(
    kind: ActorKind,
    space: SpaceKindCase,
    status: RecordStatus,
    has_open_flag: bool,
) -> bool {
    if kind == ActorKind::Banned || !allowed_space(kind, space) {
        return false;
    }
    if kind == ActorKind::Admin
        && space == SpaceKindCase::Commons
        && (status == RecordStatus::Hidden || has_open_flag)
    {
        return true;
    }
    match status {
        RecordStatus::Published => base_space_readable(kind, space),
        RecordStatus::Pending => user(kind) == AUTHOR,
        RecordStatus::Hidden => {
            user(kind) == AUTHOR
                || (space == SpaceKindCase::Commons && kind == ActorKind::Admin)
                || (matches!(space, SpaceKindCase::OrgActive | SpaceKindCase::OrgReadOnly)
                    && role(kind, space) == Some(OrgRole::Owner))
        }
    }
}

/// The independent decision table used as the oracle.
fn expected(
    kind: ActorKind,
    space_kind: SpaceKindCase,
    status: RecordStatus,
    action: Act,
) -> Result<(), Denied> {
    if kind == ActorKind::Banned {
        return FB;
    }

    let is_author = user(kind) == AUTHOR;
    let is_admin = kind == ActorKind::Admin;
    let is_read_only = kind == ActorKind::ReadOnly;
    let org_space = matches!(
        space_kind,
        SpaceKindCase::OrgActive | SpaceKindCase::OrgReadOnly
    );
    let org_owner = org_space && role(kind, space_kind) == Some(OrgRole::Owner);
    let org_read_only = space_kind == SpaceKindCase::OrgReadOnly && org_space;
    let readable = base_record_readable(kind, space_kind, status, false);
    let space_readable = base_space_readable(kind, space_kind);

    match action {
        Act::Read => {
            if readable {
                OK
            } else {
                NF
            }
        }
        Act::Write => {
            if !space_readable {
                NF
            } else if is_read_only {
                RO
            } else if org_read_only {
                OR
            } else {
                OK
            }
        }
        Act::Attest => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else if status != RecordStatus::Published {
                IS
            } else if org_read_only {
                OR
            } else {
                OK
            }
        }
        Act::Flag => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else if status != RecordStatus::Published {
                IS
            } else if space_kind == SpaceKindCase::Personal || is_author {
                FB
            } else {
                OK
            }
        }
        Act::Hide => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else {
                let handler = match space_kind {
                    SpaceKindCase::Commons => is_admin,
                    SpaceKindCase::OrgActive | SpaceKindCase::OrgReadOnly => org_owner,
                    SpaceKindCase::Personal => false,
                };
                if !handler {
                    FB
                } else if status != RecordStatus::Published {
                    IS
                } else {
                    OK
                }
            }
        }
        Act::Edit | Act::Publish => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else if !is_author {
                FB
            } else if status != RecordStatus::Pending {
                IS
            } else {
                OK
            }
        }
        Act::Delete => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else if is_author || org_owner {
                OK
            } else {
                FB
            }
        }
        Act::Share => {
            if !readable {
                NF
            } else if is_read_only {
                RO
            } else if !is_author {
                FB
            } else if space_kind == SpaceKindCase::Commons || status != RecordStatus::Published {
                IS
            } else {
                OK
            }
        }
        Act::Export => {
            if !allowed_space(kind, space_kind) {
                NF
            } else if (space_kind == SpaceKindCase::Personal && is_author)
                || (org_space && org_owner)
            {
                OK
            } else {
                FB
            }
        }
        Act::ManageOrg | Act::ManageBilling => {
            if !allowed_space(kind, space_kind) {
                NF
            } else if is_read_only {
                RO
            } else if org_space && org_owner {
                OK
            } else {
                FB
            }
        }
        Act::Invite => {
            if !allowed_space(kind, space_kind) {
                NF
            } else if is_read_only {
                RO
            } else if !(org_space && org_owner) {
                FB
            } else if org_read_only {
                OR
            } else {
                OK
            }
        }
    }
}

#[test]
fn exhaustive_actor_space_status_action_matrix() {
    let mut cases = 0usize;
    for kind in ACTOR_KINDS {
        for space_kind in SPACE_KINDS {
            for status in STATUSES {
                for action in ACTIONS {
                    cases += 1;
                    assert_eq!(
                        run(kind, space_kind, status, action, false),
                        expected(kind, space_kind, status, action),
                        "case: actor={kind:?} space={space_kind:?} status={status:?} action={action:?}"
                    );
                }
            }
        }
    }
    assert_eq!(cases, 9 * 4 * 3 * 13);
    assert!(cases >= 150);
}

#[test]
fn actions_are_status_independent_where_expected() {
    for kind in ACTOR_KINDS {
        for space_kind in SPACE_KINDS {
            for status in STATUSES {
                for action in [
                    Act::Write,
                    Act::Export,
                    Act::ManageOrg,
                    Act::ManageBilling,
                    Act::Invite,
                ] {
                    assert_eq!(
                        run(kind, space_kind, status, action, false),
                        run(kind, space_kind, RecordStatus::Published, action, false),
                        "status must not matter for {action:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn platform_admin_can_read_flagged_commons_records() {
    let admin = actor(ActorKind::Admin);
    let pending = record(
        ActorKind::Admin,
        SpaceKindCase::Commons,
        RecordStatus::Pending,
        true,
    );
    assert!(can_read_record(&admin, &pending));
    assert_eq!(
        ma3_core::policy::authorize(&admin, Action::ReadRecord(&pending)),
        Ok(())
    );

    let pending_clean = record(
        ActorKind::Admin,
        SpaceKindCase::Commons,
        RecordStatus::Pending,
        false,
    );
    assert!(!can_read_record(&admin, &pending_clean));
    assert_eq!(
        ma3_core::policy::authorize(&admin, Action::ReadRecord(&pending_clean)),
        Err(Denied::NotFound)
    );
}

#[test]
fn platform_admin_gets_no_private_space_read_access() {
    let admin = actor(ActorKind::Admin);
    for space_kind in [SpaceKindCase::Personal, SpaceKindCase::OrgActive] {
        let record = record(ActorKind::Admin, space_kind, RecordStatus::Published, false);
        assert!(!can_read_space(&admin, &record.space));
        assert_eq!(
            ma3_core::policy::authorize(&admin, Action::ReadRecord(&record)),
            Err(Denied::NotFound)
        );
    }
}

#[test]
fn space_restricted_credentials_behave_as_not_found() {
    let restricted = actor(ActorKind::RestrictCommons);
    let personal = record(
        ActorKind::RestrictCommons,
        SpaceKindCase::Personal,
        RecordStatus::Published,
        false,
    );
    assert_eq!(
        ma3_core::policy::authorize(&restricted, Action::ReadRecord(&personal)),
        Err(Denied::NotFound)
    );
    assert_eq!(
        ma3_core::policy::authorize(&restricted, Action::Delete(&personal)),
        Err(Denied::NotFound)
    );
    assert_eq!(
        ma3_core::policy::authorize(&restricted, Action::Write(&personal.space)),
        Err(Denied::NotFound)
    );
}

#[test]
fn filter_readable_spaces_preserves_order_and_excludes_private() {
    let other = actor(ActorKind::Other);
    let spaces = vec![
        space(ActorKind::Other, SpaceKindCase::OrgActive),
        space(ActorKind::Other, SpaceKindCase::Commons),
        space(ActorKind::Other, SpaceKindCase::Personal),
    ];
    let readable = filter_readable_spaces(&other, &spaces);
    assert_eq!(readable.len(), 1);
    assert_eq!(readable[0].kind, SpaceKind::Commons);

    let author = actor(ActorKind::Author);
    let author_spaces = vec![
        space(ActorKind::Author, SpaceKindCase::OrgActive),
        space(ActorKind::Author, SpaceKindCase::Commons),
        space(ActorKind::Author, SpaceKindCase::Personal),
    ];
    let readable = filter_readable_spaces(&author, &author_spaces);
    assert_eq!(readable.len(), 3);
    assert_eq!(readable[0].kind, SpaceKind::Org);
    assert_eq!(readable[1].kind, SpaceKind::Commons);
    assert_eq!(readable[2].kind, SpaceKind::Personal);

    let banned = actor(ActorKind::Banned);
    assert!(filter_readable_spaces(&banned, &spaces).is_empty());
}
