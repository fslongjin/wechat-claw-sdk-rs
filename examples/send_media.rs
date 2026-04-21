use std::path::PathBuf;

use tokio::time::{Duration, interval};
use wechat_claw_sdk_rs::{
    DEFAULT_BASE_URL, InboundEvent, MemoryStateStore, PollControl, SendMediaRequest,
    WeixinClawClient,
};

const HEARTBEAT_INTERVAL_SECS: u64 = 30;

#[derive(Debug)]
struct SendMediaConfig {
    account_id: String,
    token: String,
    base_url: String,
    file_path: PathBuf,
    text: String,
}

impl SendMediaConfig {
    fn parse() -> Result<Option<Self>, String> {
        let mut args = std::env::args().skip(1);
        let mut account_id = None;
        let mut token = None;
        let mut base_url = None;
        let mut file_path = None;
        let mut text = None;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(None),
                "--account-id" => {
                    account_id = Some(next_arg_value(&mut args, "--account-id")?);
                }
                "--token" => {
                    token = Some(next_arg_value(&mut args, "--token")?);
                }
                "--base-url" => {
                    base_url = Some(next_arg_value(&mut args, "--base-url")?);
                }
                "--file" => {
                    file_path = Some(PathBuf::from(next_arg_value(&mut args, "--file")?));
                }
                "--text" => {
                    text = Some(next_arg_value(&mut args, "--text")?);
                }
                value if file_path.is_none() => {
                    file_path = Some(PathBuf::from(value));
                }
                unknown => {
                    return Err(format!("未知参数: {unknown}\n\n{}", usage("send_media")));
                }
            }
        }

        let account_id = account_id
            .or_else(|| std::env::var("WEIXIN_ACCOUNT_ID").ok())
            .unwrap_or_else(|| "bot-1".to_string());
        let token = token
            .or_else(|| std::env::var("WEIXIN_BOT_TOKEN").ok())
            .ok_or_else(|| format!("缺少 bot token。\n\n{}", usage("send_media")))?;
        let base_url = base_url
            .or_else(|| std::env::var("WEIXIN_BOT_BASE_URL").ok())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let file_path = file_path
            .ok_or_else(|| format!("缺少要发送的文件路径。\n\n{}", usage("send_media")))?;
        let text = text.unwrap_or_default();

        Ok(Some(Self {
            account_id,
            token,
            base_url,
            file_path,
            text,
        }))
    }
}

fn next_arg_value(
    args: &mut impl Iterator<Item = String>,
    flag: &'static str,
) -> Result<String, String> {
    args.next()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("参数 {flag} 缺少取值。\n\n{}", usage("send_media")))
}

fn usage(example_name: &str) -> String {
    format!(
        "用法:\n  cargo run --example {example_name} -- <file_path> [--account-id <id>] [--token <token>] [--base-url <url>] [--text <caption>]\n  cargo run --example {example_name} -- --file <file_path> [--account-id <id>] [--token <token>] [--base-url <url>] [--text <caption>]\n\n行为:\n  示例启动后会等待第一条用户消息，然后把指定文件自动回给该用户一次，并退出。\n\n推荐方式:\n  export WEIXIN_BOT_TOKEN=\"<token>\"\n  export WEIXIN_ACCOUNT_ID=\"<account_id>\"   # 可选，默认 bot-1\n  export WEIXIN_BOT_BASE_URL=\"{DEFAULT_BASE_URL}\"   # 可选\n  cargo run --example {example_name} -- ./demo.pdf\n"
    )
}

fn message_preview(text: &str) -> String {
    const MAX_CHARS: usize = 60;
    let mut preview = String::new();
    let mut chars = text.chars();
    for _ in 0..MAX_CHARS {
        let Some(ch) = chars.next() else {
            return text.replace('\n', "\\n");
        };
        preview.push(ch);
    }
    format!("{}...", preview.replace('\n', "\\n"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(config) = SendMediaConfig::parse().map_err(std::io::Error::other)? else {
        println!("{}", usage("send_media"));
        return Ok(());
    };

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .build()?;
    client
        .attach_account(&config.account_id, &config.token, &config.base_url, None)
        .await?;
    println!(
        "send_media 已启动，account_id={} base_url={} file_path={}",
        config.account_id,
        config.base_url,
        config.file_path.display()
    );
    println!(
        "等待第一条用户消息；收到后会自动回文件一次。每 {} 秒打印一次心跳。",
        HEARTBEAT_INTERVAL_SECS
    );

    let heartbeat_account_id = config.account_id.clone();
    let heartbeat_base_url = config.base_url.clone();
    let heartbeat_file_path = config.file_path.display().to_string();
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            println!(
                "[send_media] 心跳：仍在等待消息 account_id={} base_url={} file_path={}",
                heartbeat_account_id, heartbeat_base_url, heartbeat_file_path
            );
        }
    });

    client
        .poll_messages(&config.account_id, |event| {
            let client = client.clone();
            let account_id = config.account_id.clone();
            let file_path = config.file_path.clone();
            let text = config.text.clone();
            async move {
                match event {
                    InboundEvent::Message(message) => {
                        println!(
                            "[send_media] 收到消息 from={} to={} body={}",
                            message.from_user_id,
                            message.to_user_id,
                            message_preview(&message.body)
                        );
                        println!(
                            "[send_media] 准备回文件给 {} file_path={}",
                            message.from_user_id,
                            file_path.display()
                        );
                        let message_id = client
                            .send_media(
                                &account_id,
                                SendMediaRequest {
                                    to_user_id: message.from_user_id,
                                    text,
                                    path: file_path,
                                    context_token: message.context_token,
                                },
                            )
                            .await?;
                        println!("[send_media] 发送成功 message_id={message_id}，示例即将退出。");
                        return Ok(PollControl::Stop);
                    }
                    InboundEvent::ProtocolError {
                        account_id,
                        ret,
                        errcode,
                        errmsg,
                    } => {
                        eprintln!(
                            "[send_media] 协议错误 account_id={} ret={ret:?} errcode={errcode:?} errmsg={errmsg:?}",
                            account_id
                        );
                    }
                    InboundEvent::SessionPaused {
                        account_id,
                        remaining,
                    } => {
                        eprintln!(
                            "[send_media] 会话暂停 account_id={} remaining={}s",
                            account_id,
                            remaining.as_secs()
                        );
                    }
                }
                Ok(PollControl::Continue)
            }
        })
        .await?;

    Ok(())
}
