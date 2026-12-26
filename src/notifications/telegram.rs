use serde_json::Value;
use std::time::Duration;

fn request(token: &str, method: &str, content: &str, body: &[u8]) -> Result<Value, String> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b)) {
        return Err("Invalid bot token.".into());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    // Transport errors can contain the entire URL.
    let bytes = agent
        .post(format!("https://api.telegram.org/bot{token}/{method}"))
        .header("Content-Type", content)
        .send(body)
        .and_then(|mut r| r.body_mut().with_config().limit(2_000_000).read_to_vec())
        .map_err(|_| "Could not reach Telegram.")?;
    let response: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid Telegram response.")?;
    if response["ok"] != true {
        // The answers to a wrong token do not say what is wrong.
        if matches!(response["error_code"].as_i64(), Some(401 | 404)) {
            return Err("Telegram does not know this bot token.".into());
        }
        return Err(response["description"]
            .as_str()
            .unwrap_or("Telegram rejected the request.")
            .replace(token, "[hidden]"));
    }
    Ok(response["result"].clone())
}

pub fn discover(token: &str) -> Result<String, String> {
    let updates = request(
        token,
        "getUpdates",
        "application/json",
        br#"{"offset":-100,"allowed_updates":["message"]}"#,
    )?;
    let chat = updates
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find_map(|entry| entry["message"]["chat"]["id"].as_i64())
        .ok_or("No recent message found. Send the bot a message and try again.")?;
    Ok(chat.to_string())
}

/// Whether the bot exists and can see the chat, without sending anything.
pub fn check(token: &str, chat: i64) -> Result<(), String> {
    let body = serde_json::json!({"chat_id":chat}).to_string();
    request(token, "getChat", "application/json", body.as_bytes()).map(drop)
}

pub fn test(token: &str, chat: i64) -> Result<(), String> {
    let body = serde_json::json!({"chat_id":chat,"text":"Plainstats · Test message"}).to_string();
    request(token, "sendMessage", "application/json", body.as_bytes()).map(drop)
}

pub fn send(token: &str, chat: i64, caption: &str, photo: &[u8]) -> Result<(), String> {
    let boundary = hex::encode(
        getrandom::u64()
            .map_err(|_| "Could not prepare message.")?
            .to_le_bytes(),
    );
    let mut body = String::new();
    for (name, value) in [("chat_id", chat.to_string()), ("caption", caption.to_owned())] {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    let mut body=format!("{body}--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"users.png\"\r\nContent-Type: image/png\r\n\r\n").into_bytes();
    body.extend(photo);
    body.extend(format!("\r\n--{boundary}--\r\n").bytes());
    request(
        token,
        "sendPhoto",
        &format!("multipart/form-data; boundary={boundary}"),
        &body,
    )
    .map(drop)
}
