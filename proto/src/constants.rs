pub const PATH_HEARTBEAT: &str = "/api/v1/heartbeat";
pub const PATH_DEREGISTER: &str = "/api/v1/deregister";
pub const PATH_ROUTE: &str = "/api/v1/route";
pub const PATH_NODES: &str = "/api/v1/nodes";

/// 内部服务与客户端统一识别与防扫描请求头
pub const HEADER_ATLAS_SECRET: &str = "X-XJTU-Atlas-Secret";

/// 默认分组名（未显式指定 group 时自动归入 "test" 组）
pub const DEFAULT_GROUP: &str = "test";
