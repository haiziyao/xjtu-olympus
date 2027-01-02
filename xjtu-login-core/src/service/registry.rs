//! 业务操作白名单。编号与 OP-001..114 一致，地址均为 WebVPN 改写前的目标。
//! 登记不代表已经验证或开放。认证跳转、票据交换和参数校验由相应适配器负责。
use super::{Error, Result};
use reqwest::Method;
use url::{Position, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Direct,
    Adaptive,
    /// 原站是 HTTP。认证请求只能经安全网关发送。
    WebVpn,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Auth {
    Anonymous,
    Portal,
    Hello,
    Jwxt,
    JwApp,
    Undergraduate,
    Postgraduate,
    Lms,
    Card,
    Coupons,
    Library,
    Venue,
    Sports,
    Gmis,
    ShortTicket,
    Rms,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Read,
    Write,
}

#[derive(Debug)]
pub(super) struct Operation {
    pub(super) id: u8,
    pub(super) method: Method,
    pub(super) url: &'static str,
    pub(super) route: Route,
    pub(super) auth: Auth,
    pub(super) effect: Effect,
}

impl Operation {
    fn enabled(&self, expected: Auth) -> bool {
        self.auth == expected && self.route != Route::Blocked && self.id != 90 // 工作人员核销流程
    }

    /// 校验凭据的逻辑目标。只对比已登记的原站与路径，调用方必须另行遵守通道限制。
    /// 查询参数由各适配器构造，不允许直接透传外部 URL。
    pub(super) fn permits(&self, auth: Auth, method: &Method, target: &Url) -> bool {
        if !self.enabled(auth) || self.method != *method || target.fragment().is_some() {
            return false;
        }
        let actual = &target[..Position::AfterPath];
        if !self.url.contains('{') {
            return self.url == actual;
        }
        let mut pieces = actual.split('/');
        for pattern in self.url.split('/') {
            let Some(value) = pieces.next() else {
                return false;
            };
            let valid = match pattern {
                "{owner}" => {
                    matches!(value, "groups" | "students") && pieces.next().is_some_and(number)
                }
                "{action}" => matches!(value, "withdraw" | "cancel"),
                "{replay}" => {
                    (1..=200).contains(&value.len())
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                }
                "{id}" if matches!(self.id, 33 | 43) => {
                    (1..=64).contains(&value.len())
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                }
                "{id}" | "{activity}" | "{upload_id}" => number(value),
                literal => value == literal,
            };
            if !valid {
                return false;
            }
        }
        pieces.next().is_none()
    }

    /// 只授权已知幂等查询在明确失效后刷新凭据。一次性票据与写入均禁止重放。
    pub(super) fn allows_refresh(&self) -> bool {
        self.enabled(self.auth)
            && self.effect == Effect::Read
            && matches!(self.id, 1..=11 | 13..=30 | 34..=40 | 44..=53 | 61..=62 | 68..=77 | 80 | 82..=87 | 91..=93 | 96..=98 | 102 | 107 | 115..=120)
    }
}

fn number(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u64>().is_ok_and(|n| n != 0)
}

/// 仅用于内部固定编号。业务输入不得直接作为下标。
pub(super) const fn operation(n: u8) -> &'static Operation {
    assert!(
        n > 0 && n as usize <= OPERATIONS.len(),
        "invalid operation ID"
    );
    &OPERATIONS[n as usize - 1]
}

/// 固定地址或带占位符的模板。此函数不授予认证或写入权限。
pub(super) const fn url(n: u8) -> &'static str {
    operation(n).url
}

pub(super) fn read_url(n: u8, expected: Auth) -> Result<&'static str> {
    if !(1..=OPERATIONS.len()).contains(&(n as usize)) {
        return Err(Error::Input("操作编号"));
    }
    let op = operation(n);
    if !op.enabled(expected) || op.effect != Effect::Read {
        return Err(Error::Unsupported("未授权的读取操作"));
    }
    Ok(op.url)
}

/// 在请求构造完成、附带站点凭据之前再次检查目标。未登记和写操作均拒绝。
pub(super) fn checked_read(auth: Auth, method: &Method, url: &Url) -> Result<&'static Operation> {
    OPERATIONS
        .iter()
        .find(|op| op.effect == Effect::Read && op.permits(auth, method, url))
        .ok_or(Error::Unsupported("未授权的读取目标"))
}

pub(super) fn anonymous_url(n: u8) -> Result<&'static str> {
    let address = read_url(n, Auth::Anonymous)?;
    let op = operation(n);
    if op.route != Route::Direct || op.method != Method::GET {
        return Err(Error::UnsupportedRoute);
    }
    Ok(address)
}

/// EX-001 为独立的扩展读取白名单，不能按 OP 编号访问或改为写入。
pub(super) const DRIVE_RESOURCES: &str = "https://lms.xjtu.edu.cn/api/user/resources";

pub(super) fn check_drive_resources(method: &Method, target: &Url) -> Result<()> {
    if method != Method::GET
        || &target[..Position::AfterPath] != DRIVE_RESOURCES
        || target.fragment().is_some()
    {
        return Err(Error::Unsupported("未授权的个人资源库目标"));
    }
    Ok(())
}

macro_rules! op {
    ($id:literal, $method:ident, $route:ident, $auth:ident, $effect:ident, $url:literal) => {
        Operation {
            id: $id,
            method: Method::$method,
            route: Route::$route,
            auth: Auth::$auth,
            effect: Effect::$effect,
            url: $url,
        }
    };
}

#[rustfmt::skip]
static OPERATIONS: [Operation; 120] = [
    // 个人资料、校园办事与消息
    op!(  1, GET,  Direct,   Portal,        Read,  "https://authx-service.xjtu.edu.cn/personal/api/v1/personal/me/user"),
    op!(  2, GET,  Direct,   Portal,        Read,  "https://transaction.xjtu.edu.cn/ttc/api/ttc/center-list/getToDoList"),
    op!(  3, GET,  Direct,   Portal,        Read,  "https://message-service.xjtu.edu.cn/center/api/v1/instantMessage/getAppMessageList/new"),
    op!(  4, GET,  WebVpn,   Hello,         Read,  "http://hello.xjtu.edu.cn/yingxin/user/afterLogin"),
    op!(  5, GET,  Direct,   Portal,        Read,  "https://transaction.xjtu.edu.cn/ttc/api/ttc/center-list/getToDoListCountNew"),
    op!(  6, GET,  Direct,   Portal,        Read,  "https://transaction.xjtu.edu.cn/ttc/api/ttc/center-list/getAppsCount"),
    op!(  7, GET,  Direct,   Portal,        Read,  "https://transaction.xjtu.edu.cn/ttc/api/ttc/center-list/getOtherCount"),
    op!(  8, GET,  Direct,   Portal,        Read,  "https://transaction.xjtu.edu.cn/ttc/ttc/person-setting/getPersonOverdueSetting"),
    op!(  9, GET,  Direct,   Portal,        Read,  "https://message-service.xjtu.edu.cn/center/api/v1/messageCenter/getPersonlCalendarList"),
    op!( 10, GET,  Direct,   Portal,        Read,  "https://message-service.xjtu.edu.cn/center/api/v1/messageCenter/listMessageRecord"),
    op!( 11, GET,  Direct,   Portal,        Read,  "https://message-service.xjtu.edu.cn/center/api/v1/instantMessage/getAppMessageListNew/count"),
    op!( 12, GET,  Direct,   Portal,        Write, "https://message-service.xjtu.edu.cn/center/api/v1/messageCenter/getMessageRecord"),
    op!( 13, GET,  Direct,   Portal,        Read,  "https://ywtb.xjtu.edu.cn/portal-api/api/proxy/service/api/rest/mobile/v2/selectMyServicesByTypeId"),
    op!( 14, GET,  Direct,   Portal,        Read,  "https://ywtb.xjtu.edu.cn/portal-api/v2/service/category/list"),
    op!( 15, GET,  Direct,   Portal,        Read,  "https://reservation.xjtu.edu.cn/api/myreservation/my"),
    op!( 16, GET,  Direct,   Portal,        Read,  "https://xjbus.xjtu.edu.cn/api/school/bus/user/pageReservationUsers"),
    // 教务
    op!( 17, GET,  Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/homeapp/api/home/currentUser.do"),
    op!( 18, POST, Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/wdkb/modules/jshkcb/dqxnxq.do"),
    op!( 19, POST, Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/cjcx/modules/cjcx/xscjcx.do"),
    op!( 20, POST, Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/studentWdksapApp/modules/wdksap/wdksap.do"),
    op!( 21, POST, Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/wspjyyapp/modules/xspj/cxdwpj.do"),
    op!( 22, POST, Direct,   Jwxt,          Read,  "https://jwxt.xjtu.edu.cn/jwapp/sys/kxjas/modules/kxjscx/cxkxjs.do"),
    op!( 23, POST, Direct,   JwApp,         Read,  "https://jwapp.xjtu.edu.cn/api/biz/v410/score/termScore"),
    // 本科课表、考勤与请假
    op!( 24, GET,  Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/service/timetable/semesters"),
    op!( 25, GET,  Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/service/timetable/weekly"),
    op!( 26, POST, Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/pc/attendance-streams/page"),
    op!( 27, POST, Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/pc/attendance-records/page"),
    op!( 28, GET,  Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/leaves/semester-window"),
    op!( 29, GET,  Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/leaves/flow-preview"),
    op!( 30, POST, Adaptive, Undergraduate, Read,  "https://bk-kq.xjtu.edu.cn/sa/student/leaves/page"),
    op!( 31, POST, Adaptive, Undergraduate, Write, "https://bk-kq.xjtu.edu.cn/sa/student/leaves"),
    op!( 32, POST, Adaptive, Undergraduate, Write, "https://bk-kq.xjtu.edu.cn/sa/student/leaves/evidence/upload"),
    op!( 33, POST, Adaptive, Undergraduate, Write, "https://bk-kq.xjtu.edu.cn/sa/student/leaves/{id}/{action}"),
    // 研究生课表、考勤与请假
    op!( 34, GET,  Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/service/timetable/semesters"),
    op!( 35, GET,  Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/service/timetable/weekly"),
    op!( 36, POST, Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/pc/attendance-streams/page"),
    op!( 37, POST, Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/pc/attendance-records/page"),
    op!( 38, GET,  Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/leaves/semester-window"),
    op!( 39, GET,  Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/leaves/flow-preview"),
    op!( 40, POST, Adaptive, Postgraduate,  Read,  "https://yjs-kq.xjtu.edu.cn/sa/student/leaves/page"),
    op!( 41, POST, Adaptive, Postgraduate,  Write, "https://yjs-kq.xjtu.edu.cn/sa/student/leaves"),
    op!( 42, POST, Adaptive, Postgraduate,  Write, "https://yjs-kq.xjtu.edu.cn/sa/student/leaves/evidence/upload"),
    op!( 43, POST, Adaptive, Postgraduate,  Write, "https://yjs-kq.xjtu.edu.cn/sa/student/leaves/{id}/{action}"),
    // 课程学习
    op!( 44, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/profile"),
    op!( 45, POST, Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/my-courses"),
    op!( 46, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/todos"),
    op!( 47, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/courses/{id}/activities"),
    op!( 48, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/activities/{id}"),
    op!( 49, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/user/storage-used"),
    op!( 50, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/activities/{id}/{owner}/submission_list"),
    // 校园卡与加餐券
    op!( 51, GET,  Direct,   Card,          Read,  "https://ncard.xjtu.edu.cn/berserker-app/ykt/tsm/queryCard"),
    op!( 52, GET,  Direct,   Card,          Read,  "https://ncard.xjtu.edu.cn/berserker-search/search/personal/turnover"),
    op!( 53, POST, Direct,   Coupons,       Read,  "https://egc.xjtu.edu.cn/app/voucher/query.page.list"),
    // 校车、公告和通讯录
    op!( 54, GET,  Direct,   Anonymous,     Read,  "https://xjbus.xjtu.edu.cn/api/school/bus/line/bus4driver"),
    op!( 55, GET,  Direct,   Anonymous,     Read,  "https://dean.xjtu.edu.cn/jxxx/jxtz2.htm"),
    op!( 56, GET,  Direct,   Anonymous,     Read,  "https://gs.xjtu.edu.cn/tzgg/pygz.htm"),
    op!( 57, GET,  Direct,   Anonymous,     Read,  "https://nic.xjtu.edu.cn/xwzx/tzgg.htm"),
    op!( 58, GET,  Direct,   Anonymous,     Read,  "https://xsc.xjtu.edu.cn/xgdt/tzgg.htm"),
    op!( 59, GET,  Direct,   Anonymous,     Read,  "https://faculty.xjtu.edu.cn/system/resource/tsites/advancesearch.jsp"),
    op!( 60, GET,  Direct,   Anonymous,     Read,  "https://workflow.xjtu.edu.cn/selectpage/site/schoolePage/getList"),
    // 图书馆与场馆
    op!( 61, GET,  WebVpn,   Library,       Read,  "http://rg.lib.xjtu.edu.cn:8086/qspace"),
    op!( 62, GET,  WebVpn,   Library,       Read,  "http://rg.lib.xjtu.edu.cn:8086/qseat"),
    op!( 63, GET,  Direct,   Anonymous,     Read,  "http://202.117.17.144:8080/web/product/productData.html"),
    op!( 64, GET,  Direct,   Anonymous,     Read,  "http://202.117.17.144:8080/web/product/findOkArea.html"),
    op!( 65, GET,  Direct,   Anonymous,     Read,  "http://202.117.17.144:8080/web/product/findLockArea.html"),
    op!( 66, GET,  WebVpn,   Venue,         Read,  "http://202.117.17.144:8080/web/yyuser/searchorder.html"),
    op!( 67, POST, WebVpn,   Venue,         Write, "http://202.117.17.144:8080/web/order/delorder.html"),
    // 体测、体育课、体育场馆与赛事
    op!( 68, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/fitness/fitnessYear"),
    op!( 69, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Report/getStudentScore"),
    op!( 70, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Report/getItemDetails"),
    op!( 71, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Report/getEyeDetails"),
    op!( 72, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/News/getSchoolNoticeList"),
    op!( 73, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/fitness/getPlan"),
    op!( 74, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/fitness/getPlanByDate"),
    op!( 75, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Appoint/getSchoolFitClassDetail"),
    op!( 76, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Appoint/checkAppoint"),
    op!( 77, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/appoint/tips"),
    op!( 78, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Appoint/setOnAppointment"),
    op!( 79, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Appoint/setOffAppointment"),
    op!( 80, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Free/getYear"),
    op!( 81, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Free/setFree"),
    op!( 82, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/course/getStudentGymScore"),
    op!( 83, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Coursemanage/homework_list"),
    op!( 84, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/User/getStudentInfo"),
    op!( 85, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Stadium/getStadiumList"),
    op!( 86, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Stadium/checkBlack"),
    op!( 87, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/stadium/orderDetails"),
    op!( 88, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/stadium/getScanAuth"),
    op!( 89, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/stadium/checkOrder"),
    op!( 90, POST, Blocked,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/stadium/getSubOrderDetails"),
    op!( 91, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/match/match_list"),
    op!( 92, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/match/mines"),
    op!( 93, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/match/detail"),
    op!( 94, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/match/join"),
    // 乐跑
    op!( 95, GET,  Direct,   Anonymous,     Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/view/kwdl/runscore_xajt.html"),
    op!( 96, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/extracurricular_activity/getTermList"),
    op!( 97, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/extracurricular_activity/getTermScore"),
    op!( 98, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Run/getTermDetail"),
    op!( 99, POST, Direct,   Sports,        Write, "https://tyxylp.xjtu.edu.cn/v3/index.php/Running/applyFreeRun"),
    // 场馆、教材、研究生成绩与座位预约
    op!(100, POST, WebVpn,   Venue,         Write, "http://202.117.17.144:8080/web/order/tobook"),
    op!(101, GET,  Direct,   Anonymous,     Read,  "https://jiaocai.lib.xjtu.edu.cn/engine2/search/search-list"),
    op!(102, GET,  Direct,   Gmis,          Read,  "https://gmis.xjtu.edu.cn/pyxx/pygl/xscjcx/index"),
    op!(103, GET,  WebVpn,   Library,       Write, "http://rg.lib.xjtu.edu.cn:8086/seat/"),
    op!(104, GET,  WebVpn,   Library,       Write, "http://rg.lib.xjtu.edu.cn:8086/updateseat/"),
    op!(105, GET,  WebVpn,   Library,       Write, "http://rg.lib.xjtu.edu.cn:8086/my/"),
    // 课程回放、附件与作业提交
    op!(106, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/lessons/{id}/player-url"),
    op!(107, GET,  Direct,   Lms,           Read,  "https://lms.xjtu.edu.cn/api/uploads/{upload_id}/blob"),
    op!(108, GET,  Direct,   ShortTicket,   Read,  "https://rms-v5.xjtu.edu.cn/api/v1/auth/embed-token"),
    op!(109, GET,  Direct,   Rms,           Read,  "https://rms-v5.xjtu.edu.cn/api/embed/lesson-activities/captures/{replay}"),
    op!(110, POST, Direct,   Lms,           Write, "https://lms.xjtu.edu.cn/api/course/activities/{activity}/submissions"),
    op!(111, POST, Direct,   Lms,           Write, "https://lms.xjtu.edu.cn/api/uploads"),
    // 教务公告细分频道
    op!(112, GET,  Direct,   Anonymous,     Read,  "https://dean.xjtu.edu.cn/jxxx/jxtz2/ksap.htm"),
    op!(113, GET,  Direct,   Anonymous,     Read,  "https://dean.xjtu.edu.cn/jxxx/jxtz2/kcap.htm"),
    op!(114, GET,  Direct,   Anonymous,     Read,  "https://dean.xjtu.edu.cn/jxxx/jxtz2/jsdc.htm"),
    // 宿舍电费查询（一卡通缴费平台）
    op!(115, GET,  Direct,   Card,          Read,  "https://ncard.xjtu.edu.cn/charge/feeitem/showFeeitem"),
    op!(116, POST, Direct,   Card,          Read,  "https://ncard.xjtu.edu.cn/charge/feeitem/getThirdData"),
    // 体育课信息与成绩（tyxylp v3 加密接口）
    op!(117, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/v3/api.php/WpCourse/myCourse"),
    op!(118, POST, Direct,   Sports,        Read,  "https://tyxylp.xjtu.edu.cn/v3/api.php/WpCourse/getStudentGymScore"),
    // 一网通办服务目录（用电缴费、网费等官方直链发现）
    op!(119, POST, Direct,   Portal,        Read,  "https://ywtb.xjtu.edu.cn/portal-api/v1/service/list"),
    op!(120, GET,  Direct,   Portal,        Read,  "https://ywtb.xjtu.edu.cn/portal-api/v1/service/getServiceInfo"),
];

const _: () = {
    let mut i = 0;
    while i < OPERATIONS.len() {
        assert!(OPERATIONS[i].id as usize == i + 1);
        i += 1;
    }
};

#[cfg(test)]
mod tests;
