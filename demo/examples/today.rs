//! 只取今天的课次，跳过考试和作业。

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;
    let today = ctx.services().composite().today().classes().await?;
    let classes = today.classes.require()?;
    if classes.is_empty() {
        println!("今天没有课");
    }
    for class in classes {
        let room = class.room.as_deref().unwrap_or("地点待定");
        println!(
            "第 {}–{} 节  {}  {room}",
            class.start, class.end, class.course
        );
    }
    Ok(())
}
