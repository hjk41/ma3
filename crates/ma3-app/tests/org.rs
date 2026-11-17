mod common;

use chrono::Duration;
use common::*;
use ma3_app::actor::RequestActor;
use ma3_app::context::{AppConfig, Mode};
use ma3_app::error::AppError;
use ma3_app::knowledge::{
    self, AttestParams, AttestVerdict, ManageAction, ManageParams, RecordPermissions, WriteParams,
};
use ma3_app::org::{self, FlagResolution};
use ma3_core::model::{FlagReason, OrgRole, SpaceKind};
use ma3_store::repo::spaces;
use sqlx::PgPool;

async fn create_org(env: &Env, who: &RequestActor, name: &str, slug: &str) -> org::OrgView {
    org::create_org(&env.ctx, who, name, slug).await.unwrap()
}

async fn write_to_org(env: &Env, who: &RequestActor, slug: &str, title: &str) -> String {
    let result = knowledge::write(
        &env.ctx,
        who,
        WriteParams {
            space: Some(slug.to_owned()),
            ..write_params(title, &long_summary(title))
        },
    )
    .await
    .unwrap();
    result.id.unwrap()
}

async fn flag_record(env: &Env, who: &RequestActor, record_id: &str, note: &str) {
    knowledge::attest(
        &env.ctx,
        who,
        AttestParams {
            record_id: record_id.to_owned(),
            verdict: AttestVerdict::Flag,
            note: Some(note.to_owned()),
            reason: Some(FlagReason::Spam),
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();
}

async fn make_read_only(env: &Env, org_id: &str) {
    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(org_id)
        .bind(env.clock.now() - Duration::days(1))
        .execute(env.pool())
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn create_org_validates_slug_reserved_and_uniqueness(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    for slug in [
        "a",
        "New Org!",
        "-leading",
        "toolongslugtoolongslugtoolongslugtoolongslugtoolong",
    ] {
        let error = org::create_org(&env.ctx, &alice, "Team", slug)
            .await
            .unwrap_err();
        assert!(
            matches!(error, AppError::Validation(_)),
            "{slug}: {error:?}"
        );
    }
    for slug in ["admin", "new", "api", "commons", "personal"] {
        let error = org::create_org(&env.ctx, &alice, "Team", slug)
            .await
            .unwrap_err();
        assert!(
            matches!(error, AppError::Validation(_)),
            "{slug}: {error:?}"
        );
    }

    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    assert_eq!(created.slug, "houdu");
    assert_eq!(created.state, ma3_core::model::OrgState::Trialing);
    assert_eq!(created.role, Some(OrgRole::Owner));
    assert_eq!(created.records, 0);

    let error = org::create_org(&env.ctx, &alice, "Again", "houdu")
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
}

#[sqlx::test(migrations = false)]
async fn create_org_points_default_space_and_audits(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;

    let default = ma3_store::repo::users::default_space_id(env.pool(), "user:alice")
        .await
        .unwrap();
    assert_eq!(default.as_deref(), Some(created.space_id.as_str()));
    let pending: bool = sqlx::query_scalar(
        "SELECT default_space_notice_pending FROM users WHERE id = 'user:alice'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert!(pending);

    let audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM admin_audit WHERE action = 'org.create'")
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(audit, 1);
}

#[sqlx::test(migrations = false)]
async fn self_host_allows_only_one_org(pool: PgPool) {
    let mut config = AppConfig::for_tests();
    config.mode = Mode::SelfHost;
    let env = Env::new(pool).await;
    let ctx = env.ctx.clone().with_config(config);
    let env = Env {
        ctx,
        clock: env.clock,
    };
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;

    create_org(&env, &alice, "One", "one").await;
    let error = org::create_org(&env.ctx, &bob, "Two", "two")
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
}

#[sqlx::test(migrations = false)]
async fn invites_enforce_expiry_revocation_and_max_uses(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let carol = env.user("user:carol", "carol").await;
    create_org(&env, &alice, "Houdu", "houdu").await;

    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, Some(1))
        .await
        .unwrap();
    assert_eq!(invite.role, OrgRole::Member);
    let stored_hash: String =
        sqlx::query_scalar("SELECT token_hash FROM org_invites WHERE id = $1")
            .bind(&invite.id)
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(stored_hash, ma3_app::crypto::sha256_hex(&invite.token));
    assert!(!stored_hash.contains(&invite.token));

    env.clock.advance(Duration::days(2));
    let error = org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::InvalidLink(_)), "{error:?}");

    let revoked = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 5, None)
        .await
        .unwrap();
    org::revoke_invite(&env.ctx, &alice, "houdu", &revoked.id)
        .await
        .unwrap();
    let error = org::accept_invite(&env.ctx, &bob, &revoked.token)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::InvalidLink(_)), "{error:?}");

    let single = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();
    let first = org::accept_invite(&env.ctx, &bob, &single.token)
        .await
        .unwrap();
    assert!(first.joined);
    let error = org::accept_invite(&env.ctx, &carol, &single.token)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::InvalidLink(_)), "{error:?}");
}

#[sqlx::test(migrations = false)]
async fn concurrent_accept_on_one_use_has_exactly_one_winner(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let carol = env.user("user:carol", "carol").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();

    let (first, second) = tokio::join!(
        org::accept_invite(&env.ctx, &bob, &invite.token),
        org::accept_invite(&env.ctx, &carol, &invite.token),
    );
    let successes = [first.is_ok(), second.is_ok()]
        .into_iter()
        .filter(|ok| *ok)
        .count();
    assert_eq!(successes, 1, "{first:?} / {second:?}");
    let uses: i32 = sqlx::query_scalar("SELECT uses FROM org_invites WHERE id = $1")
        .bind(&invite.id)
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(uses, 1);
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM org_members WHERE org_id = $1")
        .bind(&created.id)
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(members, 2, "owner + one accepted invite");
}

#[sqlx::test(migrations = false)]
async fn last_owner_cannot_leave_or_be_demoted(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;

    let error = org::leave_org(&env.ctx, &alice, "houdu").await.unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
    let error = org::change_role(&env.ctx, &alice, "houdu", "user:alice", OrgRole::Member)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
    assert!(error.to_string().contains("promote"), "{error}");

    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Owner, 1, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    assert_eq!(created.role, Some(OrgRole::Owner));

    org::change_role(&env.ctx, &alice, "houdu", "user:alice", OrgRole::Member)
        .await
        .unwrap();
    let members = org::list_members(&env.ctx, &bob, "houdu").await.unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(
        members
            .iter()
            .find(|m| m.user_id == "user:alice")
            .unwrap()
            .role,
        OrgRole::Member
    );
}

#[sqlx::test(migrations = false)]
async fn removing_a_member_keeps_org_records(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    let record_id = write_to_org(&env, &bob, "houdu", "keep after removal").await;

    org::remove_member(&env.ctx, &alice, "houdu", "user:bob")
        .await
        .unwrap();

    let space_id: String = sqlx::query_scalar("SELECT space_id FROM records WHERE id = $1")
        .bind(&record_id)
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(space_id, created.space_id);
    let author: String = sqlx::query_scalar("SELECT author_id FROM records WHERE id = $1")
        .bind(&record_id)
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(author, "user:bob");

    // The removed member can no longer read the org record; the owner can.
    assert!(knowledge::get(&env.ctx, &bob, &record_id).await.is_err());
    let view = knowledge::get(&env.ctx, &alice, &record_id).await.unwrap();
    assert_eq!(view.space.kind, SpaceKind::Org);
}

#[sqlx::test(migrations = false)]
async fn owner_moderates_others_records_and_flags(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let carol = env.user("user:carol", "carol").await;
    create_org(&env, &alice, "Houdu", "houdu").await;
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &carol, &invite.token)
        .await
        .unwrap();

    let hidden_id = write_to_org(&env, &bob, "houdu", "hide me").await;
    org::hide_record(&env.ctx, &alice, &hidden_id, Some("policy"))
        .await
        .unwrap();
    let row = ma3_store::repo::records::get(env.pool(), &hidden_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "hidden");
    assert_eq!(row.hidden_reason.as_deref(), Some("policy"));
    assert!(knowledge::get(&env.ctx, &carol, &hidden_id).await.is_err());

    let deleted_id = write_to_org(&env, &bob, "houdu", "delete me").await;
    knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: deleted_id.clone(),
            action: ManageAction::Delete,
            fields: None,
        },
    )
    .await
    .unwrap();
    assert!(
        ma3_store::repo::records::get(env.pool(), &deleted_id)
            .await
            .unwrap()
            .is_none()
    );

    let flagged_id = write_to_org(&env, &bob, "houdu", "flag me").await;
    flag_record(&env, &carol, &flagged_id, "looks like spam").await;
    let flags = org::list_org_flags(&env.ctx, &alice, "houdu")
        .await
        .unwrap();
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].record_id, flagged_id);
    assert_eq!(flags[0].reporter, "carol");
    org::resolve_flag(
        &env.ctx,
        &alice,
        "houdu",
        &flags[0].id,
        FlagResolution::Dismiss,
    )
    .await
    .unwrap();
    assert!(
        org::list_org_flags(&env.ctx, &alice, "houdu")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        ma3_store::repo::records::get(env.pool(), &flagged_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "published"
    );

    let second = write_to_org(&env, &bob, "houdu", "hide from flag").await;
    flag_record(&env, &carol, &second, "privacy leak").await;
    let flags = org::list_org_flags(&env.ctx, &alice, "houdu")
        .await
        .unwrap();
    org::resolve_flag(
        &env.ctx,
        &alice,
        "houdu",
        &flags[0].id,
        FlagResolution::Hide,
    )
    .await
    .unwrap();
    assert_eq!(
        ma3_store::repo::records::get(env.pool(), &second)
            .await
            .unwrap()
            .unwrap()
            .status,
        "hidden"
    );
}

#[sqlx::test(migrations = false)]
async fn read_only_org_rejects_writes_attestations_manage_and_join(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    let record_id = write_to_org(&env, &bob, "houdu", "before read only").await;
    let pending_invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();
    make_read_only(&env, &created.id).await;

    let error = knowledge::write(
        &env.ctx,
        &bob,
        WriteParams {
            space: Some("houdu".to_owned()),
            ..write_params("blocked", &long_summary("blocked"))
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "org_read_only");

    let error = knowledge::attest(
        &env.ctx,
        &bob,
        AttestParams {
            record_id: record_id.clone(),
            verdict: AttestVerdict::Confirm,
            note: None,
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "org_read_only");

    let error = knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: record_id.clone(),
            action: ManageAction::Edit,
            fields: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "org_read_only");

    let carol = env.user("user:carol", "carol").await;
    let error = org::accept_invite(&env.ctx, &carol, &pending_invite.token)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "org_read_only");

    // Reads and searches remain available.
    knowledge::get(&env.ctx, &bob, &record_id).await.unwrap();
    let results = knowledge::search(
        &env.ctx,
        &bob,
        ma3_app::knowledge::SearchParams {
            query: "before read only".to_owned(),
            scope: ma3_app::knowledge::Scope::Private,
            space: Some("houdu".to_owned()),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            limit: 20,
        },
    )
    .await
    .unwrap();
    assert!(!results.results.is_empty());

    // Moderation is never blocked by billing: the owner can still hide, and the
    // author can still delete.
    org::hide_record(&env.ctx, &alice, &record_id, Some("leaked secret"))
        .await
        .unwrap();
    knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: record_id.clone(),
            action: ManageAction::Delete,
            fields: None,
        },
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn record_permissions_expose_owner_moderation(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let carol = env.user("user:carol", "carol").await;
    create_org(&env, &alice, "Houdu", "houdu").await;
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 2, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &carol, &invite.token)
        .await
        .unwrap();
    let record_id = write_to_org(&env, &bob, "houdu", "permissions").await;

    let owner: RecordPermissions = knowledge::permissions(&env.ctx, &alice, &record_id)
        .await
        .unwrap();
    assert!(!owner.is_author);
    assert!(owner.can_delete);
    assert!(owner.can_hide);

    let author = knowledge::permissions(&env.ctx, &bob, &record_id)
        .await
        .unwrap();
    assert!(author.is_author);
    assert!(author.can_delete);
    assert!(!author.can_hide);

    let member = knowledge::permissions(&env.ctx, &carol, &record_id)
        .await
        .unwrap();
    assert!(!member.can_delete);
    assert!(!member.can_hide);
}

#[sqlx::test(migrations = false)]
async fn org_and_personal_quotas_are_enforced(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    sqlx::query(
        "INSERT INTO subscriptions (org_id, plan, billing_mode, seats, status) \
         VALUES ($1, 'team', 'auto', 1, 'active')",
    )
    .bind(&created.id)
    .execute(env.pool())
    .await
    .unwrap();

    seed_records(env.pool(), &created.space_id, "user:alice", 20_000).await;
    let error = knowledge::write(
        &env.ctx,
        &alice,
        WriteParams {
            space: Some("houdu".to_owned()),
            ..write_params("over quota", &long_summary("over quota"))
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::QuotaExceeded(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("20000"), "{message}");

    let personal = spaces::personal_space_id(env.pool(), "user:alice")
        .await
        .unwrap()
        .unwrap();
    seed_records(env.pool(), &personal, "user:alice", 5_000).await;
    let error = knowledge::write(
        &env.ctx,
        &alice,
        WriteParams {
            space: Some("personal".to_owned()),
            ..write_params("personal over", &long_summary("personal over"))
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::QuotaExceeded(_)), "{error:?}");
    assert!(error.to_string().contains("5000"), "{error}");
}

async fn seed_records(pool: &PgPool, space_id: &str, author_id: &str, count: i64) {
    sqlx::query(
        r#"
        INSERT INTO records
            (id, space_id, author_id, status, title, summary, outcome, size_bytes,
             content_hash, search_text)
        SELECT 'vk_seed_' || $1 || '_' || g, $1, $2, 'published', 'seed', 'seed', 'info', 1,
               'h', 's'
        FROM generate_series(1, $3) AS g
        "#,
    )
    .bind(space_id)
    .bind(author_id)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn e2e_create_invite_accept_default_write_and_owner_hide(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let created = create_org(&env, &alice, "Houdu", "houdu").await;
    println!(
        "created org {} slug={} state={:?}",
        created.id, created.slug, created.state
    );
    let invite = org::create_invite(&env.ctx, &alice, "houdu", OrgRole::Member, 1, None)
        .await
        .unwrap();
    println!("invite token (returned once): {}", invite.token);
    let accepted = org::accept_invite(&env.ctx, &bob, &invite.token)
        .await
        .unwrap();
    assert!(accepted.joined);
    assert_eq!(accepted.org.id, created.id);
    println!("bob joined org: {}", accepted.joined);

    // A new API key belongs to bob but defaults to the org (L1-18).
    let key = ma3_app::account::create_key(&env.ctx, &bob, "org", false, None, None, None)
        .await
        .unwrap();
    let key_actor = ma3_app::account::authenticate_key(&env.ctx, &key.plaintext)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        key_actor.default_space_id.as_deref(),
        Some(created.space_id.as_str())
    );
    println!("new key default space = {:?}", key_actor.default_space_id);
    let written = knowledge::write(
        &env.ctx,
        &key_actor,
        write_params("agent write", &long_summary("agent write")),
    )
    .await
    .unwrap();
    assert_eq!(written.space.handle.as_deref(), Some("houdu"));
    println!("ma3_write target space = {:?}", written.space.handle);
    let record_id = written.id.unwrap();
    assert_eq!(
        ma3_store::repo::records::get(env.pool(), &record_id)
            .await
            .unwrap()
            .unwrap()
            .space_id,
        created.space_id
    );

    org::hide_record(&env.ctx, &alice, &record_id, None)
        .await
        .unwrap();
    println!("owner hid record {record_id}");
    assert_eq!(
        ma3_store::repo::records::get(env.pool(), &record_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "hidden"
    );
}
