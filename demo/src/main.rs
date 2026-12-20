mod report;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;

    // 默认 Auto。只需在这里选择想看的数据。
    println!("正在查询个人资料、学期、成绩摘要和校园卡余额…");
    let services = ctx.services();
    let me = services.composite().me().term().gpa().balance().await?;
    report::show(me)?;
    Ok(())
}
