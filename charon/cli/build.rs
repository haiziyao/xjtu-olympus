fn main() {
    #[cfg(feature = "gui")]
    {
        slint_build::compile("ui/app.slint").expect("编译 charon Slint 界面失败");
    }
}
