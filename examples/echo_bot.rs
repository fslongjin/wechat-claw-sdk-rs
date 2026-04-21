use tokio::time::{Duration, interval};
use wechat_claw_sdk_rs::{
    DEFAULT_BASE_URL, InboundEvent, MemoryStateStore, PollControl, SendTextRequest,
    WeixinClawClient,
};

const HEARTBEAT_INTERVAL_SECS: u64 = 30;

#[derive(Debug)]
struct EchoBotConfig {
    account_id: String,
    token: String,
    base_url: String,
}

impl EchoBotConfig {
    fn parse() -> Result<Option<Self>, String> {
        let mut args = std::env::args().skip(1);
        let mut account_id = None;
        let mut token = None;
        let mut base_url = None;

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
                unknown => {
                    return Err(format!("未知参数: {unknown}\n\n{}", usage("echo_bot")));
                }
            }
        }

        let account_id = account_id
            .or_else(|| std::env::var("WEIXIN_ACCOUNT_ID").ok())
            .unwrap_or_else(|| "bot-1".to_string());
        let token = token
            .or_else(|| std::env::var("WEIXIN_BOT_TOKEN").ok())
            .ok_or_else(|| format!("缺少 bot token。\n\n{}", usage("echo_bot")))?;
        let base_url = base_url
            .or_else(|| std::env::var("WEIXIN_BOT_BASE_URL").ok())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());

        Ok(Some(Self {
            account_id,
            token,
            base_url,
        }))
    }
}

fn next_arg_value(
    args: &mut impl Iterator<Item = String>,
    flag: &'static str,
) -> Result<String, String> {
    args.next()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("参数 {flag} 缺少取值。\n\n{}", usage("echo_bot")))
}

fn usage(example_name: &str) -> String {
    format!(
        "用法:\n  cargo run --example {example_name} -- [--account-id <id>] [--token <token>] [--base-url <url>]\n\n推荐方式:\n  export WEIXIN_BOT_TOKEN=\"<token>\"\n  export WEIXIN_ACCOUNT_ID=\"<account_id>\"   # 可选，默认 bot-1\n  export WEIXIN_BOT_BASE_URL=\"{DEFAULT_BASE_URL}\"   # 可选\n  cargo run --example {example_name}\n"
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

fn media_summary(message: &wechat_claw_sdk_rs::InboundMessage) -> String {
    if message.media.is_empty() {
        "none".to_string()
    } else {
        message
            .media
            .iter()
            .map(|media| format!("{:?}/{:?}", media.kind, media.role))
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(config) = EchoBotConfig::parse().map_err(std::io::Error::other)? else {
        println!("{}", usage("echo_bot"));
        return Ok(());
    };

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .build()?;
    client
        .attach_account(&config.account_id, &config.token, &config.base_url, None)
        .await?;
    println!(
        "echo_bot 已启动，account_id={} base_url={}",
        config.account_id, config.base_url
    );
    println!(
        "开始长轮询；如果暂时没有新消息，每 {} 秒会打印一次心跳日志。",
        HEARTBEAT_INTERVAL_SECS
    );

    let heartbeat_account_id = config.account_id.clone();
    let heartbeat_base_url = config.base_url.clone();
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            println!(
                "[echo_bot] 心跳：仍在轮询 account_id={} base_url={}",
                heartbeat_account_id, heartbeat_base_url
            );
        }
    });

    client
        .poll_messages(&config.account_id, |event| {
            let client = client.clone();
            let account_id = config.account_id.clone();
            async move {
                match event {
                    InboundEvent::Message(message) => {
                        let preview = message_preview(&message.body);
                        println!(
                            "[echo_bot] 收到消息 from={} to={} body={} media={}",
                            message.from_user_id,
                            message.to_user_id,
                            preview,
                            media_summary(&message)
                        );
                        if message.body.trim().is_empty() && message.media.is_empty() {
                            println!("[echo_bot] 跳过空消息。");
                            return Ok(PollControl::Continue);
                        }
                        if message.body.trim().is_empty() {
                            println!(
                                "[echo_bot] 当前示例只回显文本；检测到 {} 个媒体项，暂不自动回复。",
                                message.media.len()
                            );
                            return Ok(PollControl::Continue);
                        }

                        let reply_text = format!("echo: {}", message.body);
                        println!(
                            "[echo_bot] 准备回复 to={} body={}",
                            message.from_user_id,
                            message_preview(&reply_text)
                        );
                        let message_id = client
                            .send_text(
                                &account_id,
                                SendTextRequest {
                                    to_user_id: message.from_user_id,
                                    text: reply_text,
                                    context_token: message.context_token,
                                },
                            )
                            .await?;
                        println!("[echo_bot] 回复成功 message_id={message_id}");
                    }
                    InboundEvent::ProtocolError {
                        account_id,
                        ret,
                        errcode,
                        errmsg,
                    } => {
                        eprintln!(
                            "[echo_bot] 协议错误 account_id={} ret={ret:?} errcode={errcode:?} errmsg={errmsg:?}",
                            account_id
                        );
                    }
                    InboundEvent::SessionPaused {
                        account_id,
                        remaining,
                    } => {
                        eprintln!(
                            "[echo_bot] 会话暂停 account_id={} remaining={}s",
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
