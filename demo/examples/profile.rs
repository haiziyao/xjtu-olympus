//! 站点接口和领域接口共用一个账号。

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;
    let services = ctx.services();
    let student = services.site().lms().profile().await?;
    let term = services.academic().term().await?;
    println!("{}，当前学期为 {term}", student.name);
    Ok(())
}
