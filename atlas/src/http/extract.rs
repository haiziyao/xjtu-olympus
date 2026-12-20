use std::str::FromStr;

use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Query, Request},
    http::{Uri, request::Parts},
};
use proto::{GroupName, ServiceName};
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// 将 JSON 解析失败映射为统一的 API 错误。
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(value) = Json::<T>::from_request(req, state).await?;
        Ok(Self(value))
    }
}

/// 将查询参数解析失败映射为统一的 API 错误。
pub struct ApiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Query(value) = Query::<T>::from_request_parts(parts, state)
            .await
            .map_err(|_| invalid_query(&parts.uri))?;
        Ok(Self(value))
    }
}

// 只在解析失败时检查已解码的参数。保留重复键，不回显请求值或框架报错。
fn invalid_query(uri: &Uri) -> ApiError {
    let fallback = ApiError::InvalidQuery {
        field: "query parameters",
        reason: "are invalid",
    };
    let Ok(Query(params)) = Query::<Vec<(String, String)>>::try_from_uri(uri) else {
        return fallback;
    };
    if uri.path() == proto::PATH_ROUTE
        && let Some(error) = label_error::<ServiceName>(&params, "service", true)
    {
        return error;
    }
    label_error::<GroupName>(&params, "group", false).unwrap_or(fallback)
}

fn label_error<T: FromStr>(
    params: &[(String, String)],
    field: &'static str,
    required: bool,
) -> Option<ApiError> {
    let mut values = params.iter().filter(|(key, _)| key == field);
    let reason = match values.next() {
        None if required => "is required",
        Some(_) if values.next().is_some() => "must be specified only once",
        Some((_, value)) if value.trim().is_empty() => "must not be blank",
        Some((_, value)) if value.parse::<T>().is_err() => {
            "must be 1-63 ASCII letters, digits or hyphens and cannot start or end with a hyphen"
        }
        _ => return None,
    };
    Some(ApiError::InvalidQuery { field, reason })
}
