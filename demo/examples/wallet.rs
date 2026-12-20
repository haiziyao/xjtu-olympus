//! 按北京时间查看本月至今的消费。金额以分为单位。
use xjtu_login_core::service::DateRange;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;
    let wallet = ctx
        .services()
        .composite()
        .wallet(DateRange::month_to_date())
        .spent()
        .daily()
        .await?;
    let total = wallet.spent.require()?;
    println!("本月支出 {}.{:02} 元", total / 100, total % 100);
    for (day, amount) in wallet.daily.require()? {
        println!("{day}  {}.{:02} 元", amount / 100, amount % 100);
    }
    Ok(())
}
