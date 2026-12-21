use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::handlers::{ok_msg, ApiResponse};
use crate::models::{Host, HostCreate, HostUpdate, HostWithGroup};
use crate::service::{self, ssh_config::SshConfigHost, AppState};

#[derive(Deserialize)]
pub struct ListQuery {
    pub gid: Option<i64>,
    /// 是否联表返回 group_name / parent_gid
    pub with_group: Option<bool>,
}

// Only complete rows returned by the host queries have a known credential
// state. Project it at the HTTP boundary, never on a backup or input model.
#[derive(Serialize)]
pub struct HostResponse<T> {
    #[serde(flatten)]
    host: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_password: Option<bool>,
}

fn password_state(protocol: &str, stored: Option<&str>) -> Option<bool> {
    (protocol == "rdp").then(|| stored.is_some_and(|s| !s.is_empty()))
}

impl From<Host> for HostResponse<Host> {
    fn from(host: Host) -> Self {
        Self {
            has_password: password_state(&host.protocol, host.password.as_deref()),
            host,
        }
    }
}

impl From<HostWithGroup> for HostResponse<HostWithGroup> {
    fn from(host: HostWithGroup) -> Self {
        Self {
            has_password: password_state(&host.protocol, host.password.as_deref()),
            host,
        }
    }
}

pub async fn list(
    State(s): State<AppState>,
    Query(q): Query<ListQuery>,
) -> AppResult<axum::response::Response> {
    if q.with_group.unwrap_or(false) {
        let rows = service::host::list_with_group(&s.db, q.gid).await?;
        Ok(
            ApiResponse::ok(rows.into_iter().map(HostResponse::from).collect::<Vec<_>>())
                .into_response(),
        )
    } else {
        let rows = service::host::list(&s.db, q.gid).await?;
        Ok(
            ApiResponse::ok(rows.into_iter().map(HostResponse::from).collect::<Vec<_>>())
                .into_response(),
        )
    }
}

pub async fn detail(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> AppResult<Json<ApiResponse<HostResponse<Host>>>> {
    let h = service::host::get_by_id(&s.db, id).await?;
    Ok(ApiResponse::ok(h.into()))
}

pub async fn create(
    State(s): State<AppState>,
    Json(input): Json<HostCreate>,
) -> AppResult<Json<ApiResponse<HostResponse<Host>>>> {
    let h = service::host::create(&s.db, &s.config.crypto_key, input).await?;
    Ok(ApiResponse::ok(h.into()))
}

pub async fn update(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<HostUpdate>,
) -> AppResult<Json<ApiResponse<HostResponse<Host>>>> {
    let h = service::host::update(&s.db, &s.config.crypto_key, id, input).await?;
    Ok(ApiResponse::ok(h.into()))
}

pub async fn delete(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> AppResult<Json<ApiResponse<serde_json::Value>>> {
    service::host::delete(&s.db, id).await?;
    Ok(ok_msg("deleted"))
}

#[derive(Deserialize)]
pub struct BatchIdsRequest {
    pub ids: Vec<i64>,
}

#[derive(Deserialize)]
pub struct BatchMoveRequest {
    pub ids: Vec<i64>,
    /// 目标目录 id；0 = 根目录
    pub gid: i64,
}

/// `POST /api/hosts/batch-delete`：批量软删除。
/// 被批量外主机作为跳板机引用的成员跳过并在 skipped 中报告（含引用方名）。
pub async fn batch_delete(
    State(s): State<AppState>,
    Json(req): Json<BatchIdsRequest>,
) -> AppResult<Json<ApiResponse<serde_json::Value>>> {
    let r = service::host::delete_many(&s.db, &req.ids).await?;
    Ok(ApiResponse::ok(serde_json::json!({
        "deleted": r.deleted,
        "skipped": r.skipped,
    })))
}

/// `POST /api/hosts/batch-restore`：批量恢复软删主机（删除撤销窗口）。
/// 父目录已删（孤儿）或跳板机目标仍为删除态的成员跳过并在 skipped 中报告。
pub async fn batch_restore(
    State(s): State<AppState>,
    Json(req): Json<BatchIdsRequest>,
) -> AppResult<Json<ApiResponse<serde_json::Value>>> {
    let r = service::host::restore_many(&s.db, &req.ids).await?;
    Ok(ApiResponse::ok(serde_json::json!({
        "restored": r.restored,
        "skipped": r.skipped,
    })))
}

/// `POST /api/hosts/batch-move`：批量移动到目标目录（gid=0 为根）。
pub async fn batch_move(
    State(s): State<AppState>,
    Json(req): Json<BatchMoveRequest>,
) -> AppResult<Json<ApiResponse<serde_json::Value>>> {
    let moved = service::host::move_many(&s.db, &req.ids, req.gid).await?;
    Ok(ApiResponse::ok(serde_json::json!({ "moved": moved })))
}

/// 解析 ~/.ssh/config，返回可导入的主机列表
pub async fn ssh_config() -> AppResult<Json<ApiResponse<Vec<SshConfigHost>>>> {
    let hosts = service::ssh_config::parse_ssh_config()
        .map_err(|e| crate::errors::AppError::Internal(format!("读取 ssh config 失败: {e}")))?;
    Ok(ApiResponse::ok(hosts))
}

#[derive(Deserialize)]
pub struct RevealRequest {
    pub password: String,
}

#[derive(Serialize)]
pub struct RevealResponse {
    pub password: Option<String>,
    pub private_key: Option<String>,
}

/// 验证操作密码后返回解密的主机凭证
pub async fn reveal(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RevealRequest>,
) -> AppResult<Json<ApiResponse<RevealResponse>>> {
    if !service::op_password::verify(&s.db, &s.config.crypto_key, &req.password).await? {
        return Err(AppError::BadRequest("incorrect operation password".into()));
    }
    let mut host = service::host::get_by_id(&s.db, id).await?;
    service::host::decrypt_credentials(&s.config.crypto_key, &mut host)?;
    Ok(ApiResponse::ok(RevealResponse {
        password: host.password,
        private_key: host.private_key,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn assert_public(row: &Value, saved: bool) {
        assert_eq!(row["has_password"], json!(saved));
        for key in ["password", "private_key", "key_passphrase"] {
            assert!(row.get(key).is_none());
        }
        assert!(!row.to_string().contains("credential-sentinel"));
    }

    #[tokio::test]
    async fn rdp_password_state_follows_storage_only() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("hosts.db");
        let s = AppState {
            db: crate::models::init_pool(&db_path).await.unwrap(),
            config: std::sync::Arc::new(crate::config::AppConfig {
                api_addr: "127.0.0.1:61000".into(),
                token: "test".into(),
                db_path,
                crypto_key: [0; 32],
            }),
            desktop: true,
        };
        let input = |protocol: &str| {
            serde_json::from_value(json!({
                "gid":0, "protocol":protocol, "name":protocol, "addr":"example.test","port":"3389",
                "username":"user","password":"credential-sentinel","has_password":false
            }))
            .unwrap()
        };
        let row = serde_json::to_value(
            create(State(s.clone()), Json(input("rdp")))
                .await
                .unwrap()
                .0,
        )
        .unwrap();
        assert_public(&row["data"], true);
        let id = row["data"]["id"].as_i64().unwrap();
        for (patch, saved) in [
            (json!({"name":"changed","has_password":false}), true),
            (json!({"password":"","has_password":true}), false),
            (json!({"has_password":true}), false),
            (json!({"password":"credential-sentinel"}), true),
        ] {
            let reply = update(
                State(s.clone()),
                Path(id),
                Json(serde_json::from_value(patch).unwrap()),
            )
            .await
            .unwrap();
            assert_public(&serde_json::to_value(reply.0).unwrap()["data"], saved);
            let one = detail(State(s.clone()), Path(id)).await.unwrap();
            assert_public(&serde_json::to_value(one.0).unwrap()["data"], saved);
            for with_group in [None, Some(true)] {
                let rows = list(
                    State(s.clone()),
                    Query(ListQuery {
                        gid: None,
                        with_group,
                    }),
                )
                .await
                .unwrap();
                let bytes = axum::body::to_bytes(rows.into_body(), 65536).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_public(&body["data"][0], saved);
            }
        }
        let mut empty: HostCreate = input("rdp");
        empty.name = "empty".into();
        empty.password = None;
        let empty = create(State(s.clone()), Json(empty)).await.unwrap();
        assert_public(&serde_json::to_value(empty.0).unwrap()["data"], false);
        let other = create(State(s), Json(input("ssh"))).await.unwrap();
        assert!(serde_json::to_value(other.0).unwrap()["data"]
            .get("has_password")
            .is_none());
    }
}
