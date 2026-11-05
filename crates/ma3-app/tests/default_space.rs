mod common;

use chrono::Duration;
use common::*;
use ma3_app::account;
use ma3_app::error::AppError;
use ma3_app::knowledge;
use ma3_store::repo::spaces;
use sqlx::PgPool;

async fn add_org(env: &Env, user_id: &str, slug: &str, name: &str) -> String {
    let org_id = format!("org_{slug}");
    let space_id = format!("sp_{slug}");
    sqlx::query(
        "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at) \
         VALUES ($1, $2::citext, $3, $4, $5)",
    )
    .bind(&org_id)
    .bind(slug)
    .bind(name)
    .bind(user_id)
    .bind(env.clock.now() + Duration::days(14))
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, 'owner')")
        .bind(&org_id)
        .bind(user_id)
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO spaces (id, kind, owner_org_id) VALUES ($1, 'org', $2)")
        .bind(&space_id)
        .bind(&org_id)
        .execute(env.pool())
        .await
        .unwrap();
    space_id
}

async fn set_user_default(env: &Env, user_id: &str, space_id: Option<&str>) {
    sqlx::query("UPDATE users SET default_space_id = $2 WHERE id = $1")
        .bind(user_id)
        .bind(space_id)
        .execute(env.pool())
        .await
        .unwrap();
}

async fn make_org_read_only(env: &Env, org_id_slug: &str) {
    sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1")
        .bind(format!("org_{org_id_slug}"))
        .bind(env.clock.now() - Duration::days(1))
        .execute(env.pool())
        .await
        .unwrap();
}

async fn key_with_default(
    env: &Env,
    who: &ma3_app::actor::RequestActor,
    default_org: &str,
) -> ma3_app::actor::RequestActor {
    let key = account::create_key(
        &env.ctx,
        who,
        "org key",
        false,
        None,
        Some(default_org.to_owned()),
        None,
    )
    .await
    .unwrap();
    account::authenticate_key(&env.ctx, &key.plaintext)
        .await
        .unwrap()
        .unwrap()
}

async fn write_no_space(env: &Env, who: &ma3_app::actor::RequestActor, title: &str) -> String {
    let result = knowledge::write(&env.ctx, who, write_params(title, &long_summary(title)))
        .await
        .unwrap();
    result.id.unwrap()
}

async fn record_space(env: &Env, record_id: &str) -> String {
    sqlx::query_scalar("SELECT space_id FROM records WHERE id = $1")
        .bind(record_id)
        .fetch_one(env.pool())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn credential_default_beats_user_default_and_falls_back_in_order(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let org_space = add_org(&env, "user:alice", "houdu", "Houdu").await;
    let personal = spaces::personal_space_id(env.pool(), "user:alice")
        .await
        .unwrap()
        .unwrap();
    set_user_default(&env, "user:alice", Some(&personal)).await;

    let key_actor = key_with_default(&env, &alice, &org_space).await;
    assert_eq!(
        key_actor.default_space_id.as_deref(),
        Some(org_space.as_str())
    );
    let result = knowledge::write(
        &env.ctx,
        &key_actor,
        write_params("credential default wins", &long_summary("credential")),
    )
    .await
    .unwrap();
    assert_eq!(result.space.handle.as_deref(), Some("houdu"));
    assert_eq!(result.space.name, "Houdu");
    assert_eq!(
        record_space(&env, result.id.as_deref().unwrap()).await,
        org_space
    );

    // A session has no credential default, so the user default applies.
    set_user_default(&env, "user:alice", Some(&org_space)).await;
    let id = write_no_space(&env, &alice, "user default wins").await;
    assert_eq!(record_space(&env, &id).await, org_space);

    // With no defaults and one private space, the fallback is personal.
    set_user_default(&env, "user:alice", None).await;
    let solo = env.user("user:solo", "solo").await;
    let personal_solo = spaces::personal_space_id(env.pool(), "user:solo")
        .await
        .unwrap()
        .unwrap();
    let id = write_no_space(&env, &solo, "fallback personal").await;
    assert_eq!(record_space(&env, &id).await, personal_solo);
}

#[sqlx::test(migrations = false)]
async fn ambiguous_fallback_lists_the_choices(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    add_org(&env, "user:alice", "houdu", "Houdu").await;

    let error = knowledge::write(
        &env.ctx,
        &alice,
        write_params("ambiguous default", &long_summary("ambiguous")),
    )
    .await
    .unwrap_err();
    let AppError::Validation(errors) = error else {
        panic!("expected validation, got {error:?}");
    };
    assert_eq!(errors[0].field, "space");
    assert!(errors[0].message.contains("houdu"), "{errors:?}");
}

#[sqlx::test(migrations = false)]
async fn invalid_defaults_are_skipped(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let org_space = add_org(&env, "user:alice", "houdu", "Houdu").await;
    let personal = spaces::personal_space_id(env.pool(), "user:alice")
        .await
        .unwrap()
        .unwrap();
    set_user_default(&env, "user:alice", Some(&personal)).await;

    // Left the org: the credential default is no longer readable.
    let key_actor = key_with_default(&env, &alice, &org_space).await;
    sqlx::query("DELETE FROM org_members WHERE user_id = 'user:alice'")
        .execute(env.pool())
        .await
        .unwrap();
    let id = write_no_space(&env, &key_actor, "left org").await;
    assert_eq!(record_space(&env, &id).await, personal);

    // Rejoin and make the org read-only.
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ('org_houdu', 'user:alice', 'member')")
        .execute(env.pool())
        .await
        .unwrap();
    make_org_read_only(&env, "houdu").await;
    let id = write_no_space(&env, &key_actor, "org read only").await;
    assert_eq!(record_space(&env, &id).await, personal);

    // A key restricted to the personal space cannot use an org default.
    sqlx::query("UPDATE orgs SET trial_ends_at = $1 WHERE id = 'org_houdu'")
        .bind(env.clock.now() + Duration::days(14))
        .execute(env.pool())
        .await
        .unwrap();
    let restricted = account::create_key(
        &env.ctx,
        &alice,
        "restricted",
        false,
        Some(vec![personal.clone()]),
        Some(org_space.clone()),
        None,
    )
    .await
    .unwrap();
    let restricted_actor = account::authenticate_key(&env.ctx, &restricted.plaintext)
        .await
        .unwrap()
        .unwrap();
    let id = write_no_space(&env, &restricted_actor, "restricted key").await;
    assert_eq!(record_space(&env, &id).await, personal);

    // Explicit space always wins, even over the credential default.
    let explicit = knowledge::write(
        &env.ctx,
        &restricted_actor,
        ma3_app::knowledge::WriteParams {
            space: Some("personal".to_owned()),
            ..write_params("explicit personal", &long_summary("explicit"))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        record_space(&env, explicit.id.as_deref().unwrap()).await,
        personal
    );
}
