//! Explicit-owner UI operations for the private assistant.
use axum::extract::Path;
use axum::{Extension, Json};
use ha_core::personal_assistant::{
    items::AssistantCheckChange, AssistantError, AssistantItemReportStyleChange, AssistantProfile,
    AssistantReportStyle, AssistantRequest, AssistantUnread, AssistantWatch,
};
use ha_core::session::SessionMeta;

use crate::error::AppError;
use crate::middleware::AuthState;
use crate::routes::helpers::session_db;

fn require_owner(auth: &AuthState) -> Result<(), AppError> {
    // The enclosing router authenticates the owner. A no-auth server does not
    // establish a private owner even though its regular API remains available.
    if !auth.auth_required() {
        return Err(AppError::forbidden(
            "Personal assistant access requires a Server Owner Token.",
        ));
    }
    Ok(())
}

#[derive(serde::Deserialize)]
pub struct UpdateProfileInput {
    pub profile: AssistantProfile,
}

pub async fn get_personal_assistant_unread(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<AssistantUnread>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(|db| db.personal_assistant_unread())
            .await?,
    ))
}

pub async fn get_personal_assistant_profile(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<AssistantProfile>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(|db| db.personal_assistant_profile())
            .await?,
    ))
}

pub async fn update_personal_assistant_profile(
    Extension(auth): Extension<AuthState>,
    Json(input): Json<UpdateProfileInput>,
) -> Result<Json<AssistantProfile>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(move |db| db.update_personal_assistant_profile(input.profile))
            .await?,
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateReportStyleInput {
    pub report_style: AssistantReportStyle,
}

pub async fn get_personal_assistant_report_style(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<AssistantReportStyle>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(|db| db.personal_assistant_report_style())
            .await?,
    ))
}

pub async fn update_personal_assistant_report_style(
    Extension(auth): Extension<AuthState>,
    Json(input): Json<UpdateReportStyleInput>,
) -> Result<Json<AssistantReportStyle>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(move |db| db.update_personal_assistant_report_style(input.report_style))
            .await?,
    ))
}

pub async fn ensure_personal_assistant_home(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<SessionMeta>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(|db| db.ensure_personal_assistant_home())
            .await?,
    ))
}

pub async fn list_personal_assistant_requests(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<Vec<AssistantRequest>>, AppError> {
    require_owner(&auth)?;
    let db = session_db()?;
    let mut requests = db.run(|db| db.list_personal_assistant_requests()).await?;
    ha_core::personal_assistant::enrich_personal_assistant_requests(&mut requests, &db).await?;
    Ok(Json(requests))
}

pub async fn cancel_personal_assistant_request(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
) -> Result<Json<AssistantRequest>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        ha_core::tools::cancel_personal_assistant_dispatch(session_db()?.clone(), id).await?,
    ))
}

pub async fn personal_assistant_inbox(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<Vec<AssistantWatch>>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(|db| db.personal_assistant_inbox())
            .await?,
    ))
}

pub async fn watch_personal_goal(
    Extension(auth): Extension<AuthState>,
    Path((session_id, goal_id)): Path<(String, String)>,
) -> Result<Json<AssistantWatch>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?
            .run(move |db| db.watch_personal_goal(&session_id, &goal_id))
            .await?,
    ))
}

pub async fn unwatch_personal_goal(
    Extension(auth): Extension<AuthState>,
    Path((session_id, goal_id)): Path<(String, String)>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    session_db()?
        .run(move |db| db.unwatch_personal_goal(&session_id, &goal_id))
        .await?;
    Ok(Json(()))
}

pub async fn list_personal_assistant_items(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<Vec<ha_core::personal_assistant::items::AssistantItem>>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?.run(|db| db.list_assistant_items()).await?,
    ))
}
pub async fn list_personal_assistant_updates(
    Extension(auth): Extension<AuthState>,
) -> Result<Json<Vec<ha_core::personal_assistant::items::AssistantUpdate>>, AppError> {
    require_owner(&auth)?;
    Ok(Json(
        session_db()?.run(|db| db.list_assistant_updates()).await?,
    ))
}
pub async fn view_personal_assistant_update(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    session_db()?
        .run(move |db| db.view_assistant_update(&id))
        .await?;
    Ok(Json(()))
}
pub async fn stop_personal_assistant_item(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    ha_core::personal_assistant::items::stop_item(session_db()?.clone(), id).await?;
    Ok(Json(()))
}
pub async fn continue_personal_assistant_item(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    session_db()?
        .run(move |db| db.continue_assistant_item(&id))
        .await?;
    Ok(Json(()))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemReportStyleInput {
    pub change: AssistantItemReportStyleChange,
}

pub async fn update_personal_assistant_item_report_style(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
    Json(input): Json<ItemReportStyleInput>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    session_db()?
        .run(move |db| db.update_assistant_item_report_style(&id, input.change))
        .await
        .map_err(|error| match error.downcast_ref::<AssistantError>() {
            Some(
                AssistantError::Conflict | AssistantError::Unavailable | AssistantError::Stopped,
            ) => AppError::conflict_with_code(
                "assistant_item_report_style_changed",
                "Refresh the item before editing its report style",
            ),
            _ => error.into(),
        })?;
    Ok(Json(()))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RescheduleCheckInput {
    pub change: AssistantCheckChange,
}

pub async fn reschedule_personal_assistant_check(
    Extension(auth): Extension<AuthState>,
    Path(id): Path<String>,
    Json(input): Json<RescheduleCheckInput>,
) -> Result<Json<()>, AppError> {
    require_owner(&auth)?;
    session_db()?
        .run(move |db| db.reschedule_assistant_check(&id, input.change))
        .await
        .map_err(|error| match error.downcast_ref::<AssistantError>() {
            Some(AssistantError::InvalidInput) => AppError::bad_request("Invalid check time"),
            Some(
                AssistantError::Conflict | AssistantError::Unavailable | AssistantError::Stopped,
            ) => AppError::conflict_with_code(
                "assistant_check_changed",
                "Refresh the check before editing",
            ),
            _ => error.into(),
        })?;
    Ok(Json(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn every_assistant_route_rejects_a_no_auth_server_before_database_access() {
        let auth = AuthState::new(None, None, false);
        let input = serde_json::from_value(serde_json::json!({
            "change": {"itemRevision": 1, "checkVersion": "test", "when": {"kind": "now"}}
        }))
        .unwrap();
        assert_eq!(
            reschedule_personal_assistant_check(
                Extension(auth.clone()),
                Path("item".into()),
                Json(input),
            )
            .await
            .unwrap_err()
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get_personal_assistant_unread(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get_personal_assistant_profile(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            update_personal_assistant_profile(
                Extension(auth.clone()),
                Json(UpdateProfileInput {
                    profile: ha_core::personal_assistant::default_assistant_profile()
                }),
            )
            .await
            .unwrap_err()
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get_personal_assistant_report_style(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            update_personal_assistant_report_style(
                Extension(auth.clone()),
                Json(UpdateReportStyleInput {
                    report_style: AssistantReportStyle::Detailed,
                }),
            )
            .await
            .unwrap_err()
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ensure_personal_assistant_home(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            list_personal_assistant_requests(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            personal_assistant_inbox(Extension(auth.clone()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            cancel_personal_assistant_request(Extension(auth.clone()), Path("request".into()))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            watch_personal_goal(
                Extension(auth.clone()),
                Path(("session".into(), "goal".into()))
            )
            .await
            .unwrap_err()
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            unwatch_personal_goal(Extension(auth), Path(("session".into(), "goal".into())))
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
    }
}
