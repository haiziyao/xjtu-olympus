//! 按外部消费者视角检查 17 个领域和 Extension。只构造 Future，不轮询业务请求。
#![cfg(feature = "service")]

use xjtu_login_core::service::prelude::*;
async fn smoke(
    ctx: &AccountContext,
    date: NaiveDate,
    term: &str,
) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let svc = ctx.services();
    let public = PublicServices::new();
    let range = DateRange::month_to_date();
    let drive = svc.extension().drive();
    drive.list().await?;
    drive
        .list()
        .folder(1)
        .keyword("讲义")
        .page(1)
        .page_size(20)
        .await?;
    drive.used_storage().await?;
    svc.profile().identity().await?;
    svc.profile().me().await?;
    svc.profile().me().with_enrollment().await?;
    svc.academic().grades().await?;
    svc.academic().grades().term(term).await?;
    svc.academic().exams().await?;
    svc.academic().exams().term(term).await?;
    svc.academic().current_term().await?;
    svc.clone()
        .postgraduate()
        .timetable()
        .classes(range)
        .await?;
    svc.academic().semester(term).grades().await?;
    svc.timetable().classes(range).await?;
    svc.timetable().classes_with_terms(range).await?;
    svc.timetable().classes_with_calendar(range).await?;
    svc.agenda().today().classes().await?;
    svc.agenda().range(range).await?;
    svc.agenda().events().await?;
    svc.attendance().records(range).await?;
    svc.leave().window().await?;
    svc.learning().courses().await?;
    svc.learning().course(1).activities().await?;
    svc.learning().activities(1).await?;
    svc.learning().activity(1).await?;
    svc.learning().storage().await?;
    svc.learning().submissions(1).await?;
    svc.tasks().pending().await?;
    svc.tasks().todos(1).await?;
    svc.tasks().counts().await?;
    svc.messages().list(1).await?;
    svc.campus().categories().await?;
    svc.finance().balance().await?;
    for transaction in svc.finance().transactions(range).await? {
        let _: bool = transaction.is_income();
    }
    svc.finance().summary(range).spent().daily().await?;
    svc.library().areas("example").await?;
    svc.library().current().await?;
    svc.library()
        .prepare_booking(Seat::new("floor", "room", "1"))
        .await?
        .preview();
    svc.learning().attachment(1).await?;
    svc.learning().replay(1).await?;
    svc.sports().fitness().years().await?;
    svc.sports().fitness().notices().page(2).await?;
    svc.sports().fitness().slots("1", "2", date).await?;
    svc.sports().running().score("term").await?;
    svc.sports().courses().student().await?;
    svc.sports().running().terms().await?;
    svc.venues().facilities().await?;
    svc.academic()
        .free_rooms(RoomWindow {
            campus: "x".into(),
            building: "y".into(),
            date,
            start: 1,
            end: 2,
        })
        .await?;
    svc.academic().evaluations(term).await?;
    svc.attendance().events().range(range).page(2).await?;
    svc.leave().history().page(2).status("pending").await?;
    svc.leave().preview(LeaveKind::Personal).await?;
    svc.tasks().overdue_settings().await?;
    svc.learning().todos().all().course(1).await?;
    svc.messages().history(1).await?;
    svc.finance().coupons().await?;
    svc.library().free_seats("example").await?;
    macro_rules! anon {
        ($client:expr) => {
            $client.bus().lines(date).await?;
            $client.notices().latest(Channel::Dean).await?;
            $client.directory().teachers("test", 0).await?;
            $client.directory().departments().await?;
            $client.library().textbooks("test", 1).await?;
            $client.venues().projects(1).await?;
            $client.venues().availability(1, date).await?;
            $client.sports().running().rules().await?;
        };
    }
    anon!(public);
    anon!(svc);
    Ok(())
}
#[test]
fn domain_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    let _ = |ctx: &AccountContext, date, term| assert_send(smoke(ctx, date, term));
}
