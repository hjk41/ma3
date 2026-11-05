//! Per-space usage for `ma3_whoami` (architecture §6.2).

use ma3_core::model::{OrgState, Plan, SpaceKind};
use ma3_core::policy::{Action, authorize};
use ma3_core::quota;
use ma3_store::repo::{rate, records};

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::AppResult;
use crate::spaces;

use super::common;
use super::types::{UsageCount, UsageSpace, UsageSummary};

/// Record counts, limits and today's Commons read usage.
pub async fn usage(ctx: &AppCtx, who: &RequestActor) -> AppResult<UsageSummary> {
    who.ensure_active()?;
    let readable = spaces::readable_spaces(ctx, who).await?;
    let mut out = Vec::with_capacity(readable.len());
    for space in readable {
        let used = records::count_in_space(&ctx.pool, space.ctx.id.as_str()).await?;
        let can_write = authorize(&who.actor, Action::Write(&space.ctx)).is_ok();
        out.push(UsageSpace {
            kind: space.ctx.kind,
            name: space.display_name.clone(),
            slug: space.handle.clone(),
            can_write,
            org_state: common::org_state(&space),
            records: UsageCount {
                used,
                limit: common::space_record_limit(&space),
            },
        });
    }

    let (reputation, age_days, _) = common::quota_inputs(ctx, who.user_id()).await?;
    let limit = i64::from(quota::commons_daily_read_limit(reputation, age_days));
    let now = ctx.clock.now();
    let bucket = common::day_bucket("commons_reads", now);
    let used =
        i64::from(rate::get(&ctx.pool, &common::user_subject(who.user_id()), &bucket).await?);

    let on_team_org = out.iter().any(|space| {
        space.kind == SpaceKind::Org && !matches!(space.org_state, None | Some(OrgState::ReadOnly))
    });
    Ok(UsageSummary {
        spaces: out,
        commons_reads_today: UsageCount {
            used,
            limit: Some(limit),
        },
        rpm: quota::rpm_limit(if on_team_org { Plan::Team } else { Plan::Free }),
    })
}
