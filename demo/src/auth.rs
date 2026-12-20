use std::io::{self, Write};
use xjtu_login_core::{Account, Answer, Challenge};

fn ask(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

pub fn read_account() -> io::Result<Account> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".env");
    let file = std::fs::File::open(path)
        .map_err(|e| io::Error::new(e.kind(), "无法读取 demo/.env，请检查文件位置和权限"))?;
    parse_account(file)
}

fn parse_account(file: impl io::Read) -> io::Result<Account> {
    let invalid = |msg| io::Error::new(io::ErrorKind::InvalidData, msg);
    let (mut username, mut password) = (None, None);
    for entry in dotenvy::from_read_iter(file) {
        // dotenvy 的原始解析错误可能包含整行密码。
        let (key, value) = entry.map_err(|_| invalid("demo/.env 格式错误"))?;
        match key.as_str() {
            "USERNAME" => username = Some(value),
            "PASSWORD" => password = Some(value),
            _ => {}
        }
    }
    let username = username.ok_or_else(|| invalid("demo/.env 缺少 USERNAME"))?;
    let password = password.ok_or_else(|| invalid("demo/.env 缺少 PASSWORD"))?;
    Account::new(&username, password).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

pub async fn challenge(step: Challenge) -> Answer {
    // 终端读输入会阻塞，放到 Tokio 的阻塞线程上。
    match tokio::task::spawn_blocking(move || prompt(step)).await {
        Ok(Ok(answer)) => answer,
        _ => Answer::Cancel,
    }
}

fn prompt(step: Challenge) -> io::Result<Answer> {
    match step {
        Challenge::ConfirmSms { .. } => {
            if ask("学校要求短信验证，发送验证码吗？[y/N] ")?.eq_ignore_ascii_case("y")
            {
                Ok(Answer::SendSms)
            } else {
                Ok(Answer::Cancel)
            }
        }
        Challenge::SmsCode => Ok(Answer::Code(rpassword::prompt_password("短信验证码 ")?)),
        Challenge::ChooseIdentity(choices) => {
            for (i, name) in choices.iter().enumerate() {
                println!("  {}. {name}", i + 1);
            }
            let index = ask("选择身份编号 ")?
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .filter(|&i| i < choices.len());
            Ok(index.map_or(Answer::Cancel, Answer::Identity))
        }
        Challenge::Captcha(image) => {
            let mut file = tempfile::Builder::new().suffix(".jpg").tempfile()?;
            file.write_all(&image)?;
            file.flush()?;
            println!("请打开图形验证码图片 {}", file.path().display());
            let code = ask("图形验证码 ")?;
            Ok(Answer::Code(code))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_test_env_without_echoing_invalid_credentials() {
        let account = parse_account(&b"USERNAME=00123\nPASSWORD='a # b'\n"[..]).unwrap();
        assert_eq!(account.username(), "00123");
        assert!(parse_account(&b"USERNAME=00123\n"[..]).is_err());
        let err = parse_account(&b"USERNAME=00123\nPASSWORD='secret"[..])
            .err()
            .unwrap();
        assert!(!format!("{err:?}").contains("secret"));
    }
}
