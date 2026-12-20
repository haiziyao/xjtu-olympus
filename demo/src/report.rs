use xjtu_login_core::service::{Me, Part, Result};

pub fn show(me: Me) -> Result<()> {
    // 本例需要本人身份。其他来源失败时，保留已经查到的项目。
    let student = me.student.require()?;
    println!("\n{} 的校园概览", student.name);
    println!("学号        {}", student.user_no);

    let enrollment = me.enrollment.value();
    let department = enrollment
        .and_then(|e| e.department.as_deref())
        .or(student.organization.department.as_deref());
    if let Some(name) = department {
        println!("院系        {name}");
    }
    if let Some(err) = me.enrollment.error() {
        eprintln!("扩展学籍未取到，保留 LMS 资料（{err}）");
    }

    item("当前学期", me.term, |term| term);
    item("累计学业", me.summary, |summary| {
        let gpa = summary
            .gpa
            .map_or_else(|| "暂无".into(), |n| format!("{n:.2}"));
        format!(
            "已获 {} 学分，按学分加权估算 GPA {gpa}",
            summary.earned_credits
        )
    });
    item("校园卡余额", me.balance, |cents| {
        format!("{:.2} 元", cents as f64 / 100.0)
    });
    Ok(())
}

fn item<T>(label: &str, part: Part<T>, format: impl FnOnce(T) -> String) {
    match part {
        Part::Ready(value) => println!("{label}    {}", format(value)),
        Part::Failed(err) => eprintln!("{label}    未取到（{err}）"),
        Part::NotRequested => {}
    }
}
