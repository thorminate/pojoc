use std::{error::Error, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};

pub mod tenant_user_query {
    include!(concat!(env!("OUT_DIR"), "/tenant_user_query.rs"));
}
pub mod user_query {
    include!(concat!(env!("OUT_DIR"), "/user_query.rs"));
}
mod compact_user_batch {
    include!(concat!(env!("OUT_DIR"), "/compact_user_batch.rs"));
}
pub mod user_batch {
    include!(concat!(env!("OUT_DIR"), "/user_batch.rs"));
}

use tenant_user_query::TenantUserQuery;
use user_batch::{User, UserBatch};
use user_query::UserQuery;

const ROUTE: &str = "/rpc/v1/directory/list-users";
const TENANT_ROUTE: &str = "/rpc/v1/directory/list-tenant-users";
const MEDIA_TYPE: &str = "application/vnd.pojoc";
const ACCEPT_VERSIONS: &str = "pojoc-accept-versions";
const BODY_LIMIT: usize = 4 * 1024;
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_USERS: usize = 32;
const REQUEST_VERSIONS: [u64; 2] = [1, 2];
const RESPONSE_VERSIONS: [u64; 3] = [1, 2, 3];

type ClientResult<T> = Result<T, Box<dyn Error>>;

#[derive(Debug, Deserialize, Serialize)]
pub struct RpcError {
    pub code: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl Error for RpcError {}

impl RpcError {
    fn new(code: &str) -> Self {
        Self { code: code.into() }
    }
}

fn failure(status: StatusCode, code: &str) -> Response {
    (status, axum::Json(RpcError::new(code))).into_response()
}

fn has_media_type(headers: &HeaderMap, media_type: &str) -> bool {
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    values.next().is_some_and(|header| {
        header
            .as_bytes()
            .eq_ignore_ascii_case(media_type.as_bytes())
    }) && values.next().is_none()
}

fn parse_versions(value: &str) -> Option<Vec<u64>> {
    if value.len() > 256 {
        return None;
    }
    value
        .split(',')
        .map(|part| {
            let part = part.trim_matches([' ', '\t']);
            if part.starts_with('0') || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse::<u32>().ok().map(u64::from)
        })
        .collect()
}

pub fn router() -> Router {
    Router::new()
        .route(ROUTE, post(serve_directory))
        .route(TENANT_ROUTE, post(serve_directory))
}

async fn serve_directory(request: Request) -> Response {
    let tenant_operation = request.uri().path() == TENANT_ROUTE;
    if !has_media_type(request.headers(), MEDIA_TYPE) {
        return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type");
    }

    let versions = request
        .headers()
        .get_all(ACCEPT_VERSIONS)
        .iter()
        .map(|header| header.to_str())
        .collect::<Result<Vec<_>, _>>();
    let Some(versions) = versions
        .ok()
        .and_then(|values| parse_versions(&values.join(", ")))
    else {
        return failure(StatusCode::BAD_REQUEST, "invalid_response_versions");
    };
    let Some(response_version) = RESPONSE_VERSIONS
        .into_iter()
        .rev()
        .find(|v| versions.contains(v))
    else {
        return failure(StatusCode::NOT_ACCEPTABLE, "unsupported_response_version");
    };

    let bytes =
        match tokio::time::timeout(DEADLINE, to_bytes(request.into_body(), BODY_LIMIT)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error))
                if error
                    .source()
                    .is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) =>
            {
                return failure(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
            }
            Ok(Err(_)) => return failure(StatusCode::BAD_REQUEST, "invalid_request"),
            Err(_) => return failure(StatusCode::REQUEST_TIMEOUT, "request_timeout"),
        };

    let reply = match if tenant_operation {
        decode_tenant_query(&bytes)
            .map(|query| list_users(query.offset, query.limit, None, Some(query.tenant_id)))
    } else {
        decode_query(&bytes).map(|query| list_users(query.offset, query.limit, query.region, None))
    } {
        Ok(reply) => reply,
        Err(pojoc::Error::UnsupportedVersion(_)) => {
            return failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_request_version",
            );
        }
        Err(_) => return failure(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    // The contract allows the informational source label to be omitted in v1.
    let mut bytes = Vec::new();
    let encoded = if response_version == 3 {
        compact_user_batch::encode(
            &mut bytes,
            &compact_user_batch::CompactUserBatch {
                users: reply
                    .users
                    .into_iter()
                    .map(|user| compact_user_batch::User {
                        id: user.id,
                        name: user.name,
                        region: user.region,
                    })
                    .collect(),
                source: reply.source,
            },
        )
    } else {
        user_batch::encode_for_version(&mut bytes, &reply, response_version)
    };
    if encoded.is_err() || bytes.len() > BODY_LIMIT {
        return failure(StatusCode::INTERNAL_SERVER_ERROR, "invalid_response");
    }
    ([(CONTENT_TYPE, MEDIA_TYPE)], Body::from(bytes)).into_response()
}

fn decode_query(bytes: &[u8]) -> pojoc::PojocResult<UserQuery<'_>> {
    let mut end = 0;
    let envelope = user_query::open_envelope(bytes, &mut end)?;
    let mut position = 0;
    let query = match envelope.version {
        1 => user_query::decode_v1(envelope.payload, &mut position),
        2 => user_query::decode_v2(envelope.payload, &mut position),
        version => return Err(pojoc::Error::UnsupportedVersion(version)),
    }?;
    if end != bytes.len() || position != envelope.payload.len() || !valid_region(query.region) {
        return Err(pojoc::Error::InvalidLength);
    }
    Ok(query)
}

fn decode_tenant_query(bytes: &[u8]) -> pojoc::PojocResult<TenantUserQuery<'_>> {
    let mut end = 0;
    let envelope = tenant_user_query::open_envelope(bytes, &mut end)?;
    let mut position = 0;
    let query = tenant_user_query::decode_v1(envelope.payload, &mut position)?;
    if end != bytes.len() || position != envelope.payload.len() {
        return Err(pojoc::Error::InvalidLength);
    }
    Ok(query)
}

fn valid_region(region: Option<&str>) -> bool {
    region.is_none_or(|value| (1..=16).contains(&value.len()))
}

fn list_users(
    offset: u32,
    limit: u8,
    region: Option<&str>,
    tenant: Option<&str>,
) -> UserBatch<'static> {
    let users = [
        (1, "Mira", "eu", "north"),
        (2, "Kai", "us", "south"),
        (3, "Sana", "eu", "north"),
    ]
    .into_iter()
    .filter(|(_, _, user_region, user_tenant)| {
        region.is_none_or(|value| value == *user_region)
            && tenant.is_none_or(|value| value == *user_tenant)
    })
    .skip(offset as usize)
    .take(limit as usize)
    .map(|(id, name, region, _)| User { id, name, region })
    .collect();
    UserBatch {
        users,
        source: "demo",
    }
}

pub async fn call_list_users(
    base_url: &str,
    query: &UserQuery<'_>,
    request_version: u64,
    response_versions: &[u64],
) -> ClientResult<ListUsersReply> {
    if !REQUEST_VERSIONS.contains(&request_version) {
        return Err(RpcError::new("unsupported_request_version").into());
    }
    if request_version == 1 && query.region.is_some() {
        return Err(RpcError::new("unsupported_feature").into());
    }
    if !valid_region(query.region) {
        return Err(RpcError::new("invalid_request").into());
    }
    let mut bytes = Vec::new();
    user_query::encode_for_version(&mut bytes, query, request_version)
        .map_err(|_| RpcError::new("invalid_request"))?;
    call_directory(base_url, ROUTE, bytes, response_versions).await
}

pub async fn call_list_tenant_users(
    base_url: &str,
    query: &TenantUserQuery<'_>,
    response_versions: &[u64],
) -> ClientResult<ListUsersReply> {
    let mut bytes = Vec::new();
    tenant_user_query::encode(&mut bytes, query).map_err(|_| RpcError::new("invalid_request"))?;
    call_directory(base_url, TENANT_ROUTE, bytes, response_versions).await
}

async fn call_directory(
    base_url: &str,
    route: &str,
    bytes: Vec<u8>,
    response_versions: &[u64],
) -> ClientResult<ListUsersReply> {
    if response_versions.is_empty()
        || response_versions
            .iter()
            .any(|v| !RESPONSE_VERSIONS.contains(v))
    {
        return Err(RpcError::new("invalid_response_versions").into());
    }
    let versions = response_versions
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if versions.len() > 256 {
        return Err(RpcError::new("invalid_response_versions").into());
    }
    let mut response = reqwest::Client::builder()
        .timeout(DEADLINE)
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .post(format!("{}{route}", base_url.trim_end_matches('/')))
        .header(CONTENT_TYPE, MEDIA_TYPE)
        .header(ACCEPT_VERSIONS, versions)
        .body(bytes)
        .send()
        .await?;

    let status = response.status();
    let expected_type = if status == StatusCode::OK {
        MEDIA_TYPE
    } else {
        "application/json"
    };
    if !has_media_type(response.headers(), expected_type) {
        return Err(RpcError::new("invalid_response").into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > BODY_LIMIT - body.len() {
            return Err(RpcError::new("body_too_large").into());
        }
        body.extend_from_slice(&chunk);
    }
    if status != StatusCode::OK {
        let error: RpcError =
            serde_json::from_slice(&body).map_err(|_| RpcError::new("invalid_response"))?;
        return Err(error.into());
    }
    let mut end = 0;
    let envelope = open_reply(&body, &mut end).map_err(|_| RpcError::new("invalid_response"))?;
    if end != body.len() || !response_versions.contains(&envelope.version) {
        return Err(RpcError::new("invalid_response").into());
    }
    Ok(ListUsersReply { body })
}

fn open_reply<'a>(body: &'a [u8], end: &mut usize) -> pojoc::PojocResult<pojoc::Envelope<'a>> {
    match user_batch::open_envelope(body, end) {
        Err(pojoc::Error::UnsupportedVersion(3)) => {
            *end = 0;
            compact_user_batch::open_envelope(body, end)
        }
        result => result,
    }
}

/// Owns the wire buffer so the decoded batch can borrow its strings.
pub struct ListUsersReply {
    body: Vec<u8>,
}

impl ListUsersReply {
    pub fn decode(&self) -> Result<UserBatch<'_>, RpcError> {
        let invalid = || RpcError::new("invalid_response");
        let envelope = open_reply(&self.body, &mut 0).map_err(|_| invalid())?;
        // Both versions start with the user count. Bound it before the
        // generated codec reserves space for the collection.
        if pojoc::read_array_len(envelope.payload, &mut 0).map_or(true, |count| count > MAX_USERS) {
            return Err(invalid());
        }
        let mut position = 0;
        let batch = match envelope.version {
            1 => user_batch::decode_v1(envelope.payload, &mut position),
            2 => user_batch::decode_v2(envelope.payload, &mut position),
            3 => compact_user_batch::decode_v3(envelope.payload, &mut position).map(|batch| {
                UserBatch {
                    users: batch
                        .users
                        .into_iter()
                        .map(|user| User {
                            id: user.id,
                            name: user.name,
                            region: user.region,
                        })
                        .collect(),
                    source: batch.source,
                }
            }),
            _ => return Err(invalid()),
        }
        .map_err(|_| invalid())?;
        if position != envelope.payload.len() {
            return Err(invalid());
        }
        Ok(batch)
    }
}
