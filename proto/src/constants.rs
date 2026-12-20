pub const PATH_HEARTBEAT: &str = "/api/v1/heartbeat";
pub const PATH_DEREGISTER: &str = "/api/v1/deregister";
pub const PATH_ROUTE: &str = "/api/v1/route";
pub const PATH_NODES: &str = "/api/v1/nodes";

/// Atlas 的公开请求标记。默认请求头名和值相同，仅用于筛选请求。
pub const HEADER_ATLAS_SECRET: &str = "X-XJTU-Atlas-Secret";

pub fn default_atlas_header() -> String {
    HEADER_ATLAS_SECRET.to_owned()
}

/// 默认分组名（未显式指定 group 时自动归入 "test" 组）
pub const DEFAULT_GROUP: &str = "test";
