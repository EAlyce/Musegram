use base64::{engine::general_purpose::{STANDARD, URL_SAFE}, Engine as _};
use grammers_session::types::DcOption;
use grammers_session::SessionData;

/// teleproto/GramJS StringSession: "1" + base64(dc_id:u8, ip, port:u16be, auth_key:256)
pub fn teleproto_to_grammers(s: &str) -> anyhow::Result<SessionData> {
    let body = s.trim().strip_prefix('1').unwrap_or(s.trim());
    let raw = STANDARD.decode(body).or_else(|_| URL_SAFE.decode(body))?;
    anyhow::ensure!(raw.len() >= 1 + 4 + 2 + 256, "session too short: {}", raw.len());
    let dc_id = raw[0] as i32;
    let auth_key: [u8; 256] = raw[raw.len() - 256..].try_into().unwrap();
    let mut data = SessionData::default();
    data.home_dc = dc_id;
    for opt in data.dc_options.values_mut() {
        if opt.id == dc_id { opt.auth_key = Some(auth_key); }
    }
    if !data.dc_options.values().any(|o: &DcOption| o.id == dc_id) {
        anyhow::bail!("unknown dc {}", dc_id);
    }
    Ok(data)
}
