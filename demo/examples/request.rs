//! 直接请求本人接口，不打印含个人信息的完整响应。
use xjtu_login_core::endpoints;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;
    let url = endpoints::LMS_PROFILE;
    let requester = ctx.requester();
    println!("预计通道为 {:?}", requester.mode_for(url).await?);
    let profile = requester.get(url).send_json().await?;
    println!(
        "已读取本人资料，共 {} 个顶层字段",
        profile.as_object().map_or(0, |obj| obj.len())
    );
    Ok(())
}
