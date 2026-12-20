use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::RouteResponse;
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
struct CachedRoute {
    response: RouteResponse,
    fetched_at: Instant,
}

#[derive(Default)]
struct CacheInner {
    routes: HashMap<(String, String), CachedRoute>,
    direct_cooldown_until: Option<Instant>,
}

/// 路由结果短期缓存 + 校内直连失败冷却状态
#[derive(Clone)]
pub struct RouterCache {
    inner: Arc<RwLock<CacheInner>>,
    route_ttl: Duration,
    direct_cooldown: Duration,
}

impl RouterCache {
    pub fn new(route_ttl: Duration, direct_cooldown: Duration) -> Self {
        Self {
            inner: Arc::new(RwLock::new(CacheInner::default())),
            route_ttl,
            direct_cooldown,
        }
    }

    pub async fn get_route(&self, group: &str, service: &str) -> Option<RouteResponse> {
        let guard = self.inner.read().await;
        let entry = guard
            .routes
            .get(&(group.to_string(), service.to_string()))?;
        if entry.fetched_at.elapsed() <= self.route_ttl {
            Some(entry.response.clone())
        } else {
            None
        }
    }

    pub async fn put_route(&self, group: &str, service: &str, response: RouteResponse) {
        let mut guard = self.inner.write().await;
        guard.routes.insert(
            (group.to_string(), service.to_string()),
            CachedRoute {
                response,
                fetched_at: Instant::now(),
            },
        );
    }

    pub async fn is_direct_cooled_down(&self) -> bool {
        let guard = self.inner.read().await;
        guard
            .direct_cooldown_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub async fn trigger_direct_cooldown(&self) {
        let mut guard = self.inner.write().await;
        guard.direct_cooldown_until = Some(Instant::now() + self.direct_cooldown);
    }

    pub async fn invalidate_all(&self) {
        let mut guard = self.inner.write().await;
        guard.routes.clear();
        guard.direct_cooldown_until = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::RequestAdvice;

    #[tokio::test]
    async fn route_cache_and_direct_cooldown_lifecycle() {
        let cache = RouterCache::new(Duration::from_millis(60), Duration::from_millis(60));
        let route = RouteResponse {
            group: "prod".parse().unwrap(),
            service_name: "community-api".parse().unwrap(),
            client_ip: "202.117.1.1".parse().unwrap(),
            request_advice: RequestAdvice::Direct,
            instances: vec![],
        };

        cache.put_route("prod", "community-api", route.clone()).await;
        assert_eq!(cache.get_route("prod", "community-api").await, Some(route));

        assert!(!cache.is_direct_cooled_down().await);
        cache.trigger_direct_cooldown().await;
        assert!(cache.is_direct_cooled_down().await);

        cache.invalidate_all().await;
        assert!(cache.get_route("prod", "community-api").await.is_none());
        assert!(!cache.is_direct_cooled_down().await);
    }
}
