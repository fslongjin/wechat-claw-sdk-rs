use std::time::Duration;

use wechat_claw_sdk_rs::{QrWaitOptions, WeixinClawClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = WeixinClawClient::builder().build()?;

    let login = client.login_qr(None).await?;
    println!("session_key: {}", login.session_key);
    println!("请扫码: {}", login.qrcode_url);

    let wait_options = QrWaitOptions {
        timeout: Duration::from_secs(300),
    };
    let result = client
        .wait_for_login(&login.session_key, wait_options)
        .await?;

    println!("登录成功");
    println!("account_id: {}", result.account_id);
    println!("base_url: {}", result.base_url.unwrap_or_default());
    println!("user_id: {}", result.user_id.unwrap_or_default());
    println!("token: {}", result.token.unwrap_or_default());
    println!("宿主现在需要自行决定是否、以及如何持久化这些信息。");

    Ok(())
}
