# grammers 0.12 调研（Musegram 转写用）

> 调研日期：2026-12-31。只记录 API 要点与可编译片段骨架，不含业务代码。
> 上游仓库已从 GitHub 迁到 Codeberg：https://codeberg.org/Lonami/grammers
> API 参考：https://docs.rs/grammers-client/latest/grammers_client/

## 0. 版本与关键结论

- 当前 crates.io 版本：`grammers-client 0.12.0`，同批 `grammers-mtsender / grammers-session / grammers-tl-types / grammers-crypto` 均为 `0.12.0`（client 的 Cargo.toml 里对它们的要求即 0.12.0，edition 2024）。
- TL layer：公开资料口径不一致——有项目记录 0.12.0 为 layer 234，也有 vendored 0.12.0 代码标注 layer 237（可能是发布后 commit）。**不要写死**，运行时打印 `grammers_client::tl::LAYER` 确认；Musegram 现为 layer 238，grammers 落后数层，raw TL 里 238 新增字段/方法可能不存在，升级 minor 版会换 layer 且 raw 类型不在 semver 保证内（patch 不换 layer，minor 会换）。
- **0.12 与旧版（≤0.7 网上大量教程）API 完全不同**，以下旧写法已不存在，不要照抄：
  - `Client::connect(Config { session, api_id, api_hash, params })` ❌
  - `client.next_update()` / `run_until_disconnected()` ❌
  - `grammers_client::types::*`、`InputMessage::text("..")` ❌
  - `Session::load_file_or_create()` / `session.save_to_file()` ❌
- 0.12 模型：`SenderPool`（连接池，持有 session + api_id）拆出 `runner`（驱动 I/O 的 future，必须 spawn）、`handle`（给 `Client::new`）、`updates`（原始 update 通道，交给 `client.stream_updates(..)` 加工）。`Client` 本身只是 handle 的友好封装，可 `clone()` 到多个 task 并发调用。
- 模块划分：`grammers_client::{client, media, message, peer, update}`，顶层重导出 `Client`、`SignInError`、`sender`（= grammers-mtsender）、`session`（= grammers-session）、`tl`（= grammers-tl-types）、`InvocationError`、`Result<T>`。
- feature flags（client）：默认 `fs`（tokio/fs，下载到文件需要）；可选 `markdown`、`html`（实体解析）、`proxy`（socks5）、`parse_invite_link`。

```toml
[dependencies]
grammers-client = "0.12.0"
grammers-mtsender = "0.12.0"
grammers-session = "0.12.0"
tokio = { version = "1", features = ["full"] }
```

## 1. Client 连接

连接是惰性的：建 pool 不发包，首次调用（如 `is_authorized`）才真正连 DC、做 auth key 交换（session 里没有 key 时）并发 `initConnection`。

```rust
use std::sync::Arc;
use grammers_client::Client;
use grammers_mtsender::SenderPool;
use grammers_session::storages::SqliteSession;

let session = Arc::new(SqliteSession::open("musegram.session").await?);
let SenderPool { runner, handle, updates } =
    SenderPool::new(Arc::clone(&session), api_id); // api_id: i32
let client = Client::new(handle);
let pool_task = tokio::spawn(runner.run()); // 不 spawn 则所有调用挂起
```

要点：

- `api_hash` 不在连接参数里，只在登录时传（`bot_sign_in` / `request_login_code`）。
- 自定义设备指纹/代理/IPv6：`SenderPool::with_configuration(session, api_id, params)`，`params: grammers_mtsender::ConnectionParams`，字段 `device_model / system_version / app_version / system_lang_code / lang_code: String`、`use_ipv6: bool`、`proxy_url: Option<String>`（需 `proxy` feature，scheme 必须 socks5），以及 retry policy 等；结构体有隐藏字段，必须用 `..ConnectionParams::default()` 补齐。注意 grammers 自行组装 `initConnection`，`lang_pack` 恒为空串、无 `params`（tz_offset），无法伪装成 tdesktop 等官方客户端的完整指纹。
- 断开：`client.disconnect()` 通知同 pool 所有 client 断开；或 drop runner task。`sign_out()` 是注销授权（之后需重新登录），不是断开，别混用。
- 错误类型：所有 API 调用返回 `grammers_client::Result<T>`，错误 `InvocationError`（含 RpcError，带 code/message，如 FLOOD_WAIT、303 迁移类）。默认配置会对小的 flood wait 自动 sleep（`ClientConfiguration`，经 `Client::with_configuration` 一类入口调整，细节查 docs）。

## 2. 登录：bot / user / 已授权判断

```rust
if !client.is_authorized().await? {
    // bot：
    let me = client.bot_sign_in(bot_token, api_hash).await?;
    // user：先 request_login_code(phone, api_hash) -> LoginToken，
    // 再 sign_in(&token, code)，遇 SignInError::PasswordRequired(pw_token)
    // 调 check_password(pw_token, password)（2FA，InvalidPassword 时换新 token 重试）
}
```

- `bot_sign_in(token, api_hash) -> Result<peer::User>`；`request_login_code(phone, api_hash)` 注意 0.12 只传 phone + api_hash（旧版还传 api_id）。
- 登录成功后 session 存储会自动落盘（Sqlite）；若用 MemorySession 则进程退出即丢，授权会变成"已登录设备列表里的孤儿"。
- 从 teleproto/Telethon 导入 auth key 时（见 §9）**不要**再调 `bot_sign_in`/`sign_in`：key 本身已绑定账号，直接 `is_authorized()` 应为 true；再登录等于新建授权。

## 3. get_me

```rust
let me = client.get_me().await?;          // peer::User
me.id();                                   // PeerId（见 §7）
me.first_name();                           // Option<&str>
me.username();                             // Option<&str>，不带 @
me.full_name();                            // String
```

便宜但仍是一次 RPC，建议启动时取一次缓存。导入 session 后用它验证 key 对应账号（与预期 user/bot id 比对）并顺带把 self peer 写进 session 缓存。

## 4. Updates 监听

```rust
use grammers_client::update::Update;

let mut stream = client.stream_updates(updates, Default::default()).await?;
loop {
    tokio::select! {
        _ = tokio::signal::ctrl_c() => break,
        update = stream.next() => {
            let update = update?; // Result<Update>，连接断开时 Err
            let handle = client.clone();
            tokio::spawn(async move { /* 处理 update */ });
        }
    }
}
```

- `stream_updates(updates_channel, config)` 保证顺序、自动补 gap（difference 请求）；但补 gap 前提是相关 peer 已在 session 缓存里，官方建议登录后至少跑一次 `iter_dialogs()` 预热缓存（bot 无 dialogs，该方法对 bot 报错，bot 场景靠 update 本身逐步缓存）。
- `Update` 为 `#[non_exhaustive]`，当前 8 个变体：`NewMessage(Message)`、`MessageEdited(Message)`、`MessageDeleted(MessageDeletion)`、`CallbackQuery`、`InlineQuery`、`InlineSend`、`GuestChatQuery`、`Raw(Raw)`。其余一切（typing、已读、置顶、reactions、成员变动等）都进 `Raw`，需自己 match `tl::enums::Update` 的 170+ 变体——Musegram 插件若依赖这些事件，Raw 分发层是必写的。
- `Message`（`grammers_client::message::Message`）常用：`id() -> i32`、`text() -> &str`、`outgoing() -> bool`、`date()`、`sender() -> Option<&Peer>`、`peer() -> Option<&Peer>`、`media() -> Option<Media>`，及快捷方法 `respond/reply/edit/delete/forward_to/download_media`。原始 TL 可经其 raw 字段拿到（`tl::enums::Message`）。
- update 处理里要并发就 clone client spawn；注意顺序敏感的插件（pmcaptcha 等）需自己串行化，grammers 不保证 spawn 后的处理顺序。

## 5. 消息：send / edit / delete / forward

peer 参数统一是 `PeerRef`（§7），不是字符串/id。文本参数 `impl Into<InputMessage>`，`&str`/`String` 可直接传。

```rust
use grammers_client::message::InputMessage;

let sent = client.send_message(peer, "hello").await?;                 // -> Message
let sent = client.send_message(peer,
    InputMessage::new().text("hi").silent(true)).await?;               // builder 式
client.edit_message(peer, msg_id, "new text").await?;                  // -> ()
let n = client.delete_messages(peer, &[id1, id2]).await?;              // -> usize，≤100 条
let fwd = client.forward_messages(dest, &[id1], source).await?;        // 注意参数序：dest, ids, source
// fwd: Vec<Option<Message>>，与 ids 等长对位，失败项为 None
let msgs = client.get_messages_by_id(peer, &[id]).await?;              // Vec<Option<Message>>
let mut hist = client.iter_messages(peer).limit(100);
while let Some(m) = hist.next().await? { /* 新 -> 旧 */ }
```

- `InputMessage::new()` builder：`.text()`、`.silent(bool)`、`.reply_markup(ReplyMarkup)`、`.photo(uploaded)`、`.document(uploaded)` 等（媒体见 §6）；回复某条消息用 `message.reply(..)` 或在 InputMessage 上设 reply_to（字段名查 docs）。空文本 edit 会被过滤为 None，可只改按钮不改正文。
- `delete_messages` 对私聊/小群无法校验 id 是否属于该 peer（API 限制），传错 id 会删错会话的消息；频道/超级群可校验。
- 相册：`client.send_album(peer, vec![InputMedia::new().caption(..).photo_url(..)])`，≤10 项，超限报 `400 MULTI_MEDIA_TOO_LONG`。
- 其他现成方法：`iter_dialogs()`、`mark_as_read(peer)`、`pin_message/unpin_message(peer, id)`、`send_reactions(peer, id, "👍")`、`search_messages(peer).query(..)`、`iter_participants(chat)`、`kick_participant`、`set_banned_rights/set_admin_rights` builder、`action(peer).oneshot/repeat/cancel`（typing 等）。

## 6. Media：upload / download

```rust
use grammers_client::message::InputMessage;

// 上传（本地文件；upload_stream(&mut stream, size, name) 传内存流，size 必须预先已知）
let uploaded = client.upload_file("/path/photo.jpg").await?;
client.send_message(peer, InputMessage::new().text("caption").photo(uploaded)).await?;
// .document(uploaded) 发文件/视频/贴纸等；文件名扩展名影响服务端类型判断，别用无扩展名假名
// 上传件有效期 < 1 天，可多次复用发送

// 下载
if let Some(media) = message.media() {
    client.download_media(&media, "/path/out.bin").await?;   // 覆盖已有文件，需 fs feature
    let mut dl = client.iter_download(&media);               // 流式分块，适合大文件/落 OpenList
    while let Some(chunk) = dl.next().await? { /* chunk: Vec<u8> */ }
}
```

- `Media` 枚举（`grammers_client::media::Media`）：`Photo / Document / Sticker / Contact` 等（non_exhaustive 思路处理）；`Document::name() / mime_type() / size()`、`Photo::id()` 等。
- 跨 DC 媒体由 pool 自动处理（downloader 示例即覆盖此景），业务层不用管 media DC 的 auth key 迁移。
- 转发已有媒体免重传：forward 或 InputMessage 复制 media 引用（builder 有对应方法，查 docs），大文件收藏优先走这条。

## 7. Peer 解析

三层类型，别混：

| 类型 | 位置 | 含义 |
|---|---|---|
| `PeerId(i64)` | `grammers_session::types` | Bot API dialog id 编码：user 正数、chat `-id`、channel `-(1000000000000+id)`；构造 `PeerId::user/chat/channel(bare_id) -> Option`、`from_bot_api_dialog_id(i64)`、`self_user()`（收藏夹哨兵）；`kind()`、`bare_id()`、`bot_api_dialog_id()` |
| `PeerAuth(i64)` | 同上 | 即 access_hash；`PeerAuth::default()` 为 ambient authority |
| `PeerRef { id, auth }` | 同上 | 调用 API 的通行证，`Into<tl::enums::InputPeer/InputUser/InputChannel>`；`PeerId::to_ambient_ref()` 用 default auth |
| `Peer`（User/Chat/Channel） | `grammers_client::peer` | 带名字等信息的完整对象，`name()`、`id()`，`to_ref().await -> Result<Option<PeerRef>>` |
| `PeerInfo` | session types | session 缓存里的精简版（id + auth + bot/is_self/channel kind） |

解析路径：

```rust
// username（贵，易 flood，务必缓存结果；name 不带 @）
if let Some(peer) = client.resolve_username("username").await? {
    if let Some(peer_ref) = peer.to_ref().await? { /* 存起来复用 */ }
}
// 收藏夹 / 自己
let me_ref = PeerId::self_user().to_ambient_ref();
// 已知 dialog：iter_dialogs() 的 dialog.peer_id() / dialog.peer_ref() / dialog.peer
// PeerRef -> Peer：client.resolve_peer(peer_ref).await?
```

要点：

- 没有 Telethon `get_entity(任意输入)` 式的万能解析；username、dialog 列表、update/message 里的 sender/peer、联系人 raw 调用，是仅有的来源。Musegram 现有"实体缓存"需映射到 grammers session 的 peer 缓存（`Session::peer/cache_peer`），且 access_hash 是 **session 绑定**的，换 session 后旧 hash 可能失效。
- ambient auth（hash=0）仅在 bot 账号、联系人、self、普通 chat 等场景被服务端接受；channel/陌生 user 必须有真实 access_hash，否则 `PEER_ID_INVALID` 一类错误。只存 bare id 不存 hash 的旧数据迁移过来不能直接用。

## 8. Raw TL invoke

```rust
use grammers_client::tl; // = grammers_tl_types

let pong = client.invoke(&tl::functions::Ping { ping_id: 0 }).await?;
// 命名空间按 TL 分组：tl::functions::messages::SendMessage { peer, message, .. }
// 类型：tl::types::*（构造体），tl::enums::*（枚举，如 enums::InputPeer::Channel(types::InputPeerChannel{..})）
// PeerRef 可直接 .into() 成 InputPeer 等
let contacts = client.invoke(&tl::functions::contacts::GetContacts { hash: 0 }).await?;
```

- 另有指定 DC 执行的 invoke 变体（媒体/迁移场景，方法名查 docs）。
- raw 层不进 semver：minor 升级 layer 时字段增删会直接编译报错，需逐个修；Musegram 若大量用 raw（插件体系必然），应把 raw 调用收敛到一层适配模块，升级时只改那里。
- 返回的 `Updates` 容器里 users/chats 不会自动进高层 PeerMap 之外的地方；用 raw 拿到新 peer 时记得 `session.cache_peer(..)`（client 内部方法默认 auto-cache，raw invoke 不保证）。

## 9. Session 存储格式

`grammers-session` 定义 `Session` trait，内置两种存储：

- `SqliteSession::open(path).await`（推荐，生产用）：SQLite 文件，表大致为 `dc_home / dc_option / peer_info / update_state / channel_state`（实现细节，非稳定格式，别直接读写表）。
- `MemorySession`（`MemorySession::default()` / `MemorySession::from(SessionData)`）：纯内存，测试或导入转换时用；不落盘。
- 自定义存储实现 `Session` trait 即可（方法：`home_dc_id/set_home_dc_id`、`dc_option/set_dc_option`、`peer/cache_peer/cache_peers/peer_ref`、`updates_state/set_update_state`，多为返回 `BoxFuture` 的 async 方法）。Musegram 若要把 session 存进自己的 DB/加密存储，走这条。

内存中间格式 `SessionData`（存储间迁移的桥梁）：

```rust
pub struct SessionData {
    pub home_dc: i32,
    pub dc_options: HashMap<i32, DcOption>,
    pub peer_infos: HashMap<PeerId, PeerInfo>,
    pub updates_state: UpdatesState, // pts/qts/date/seq + 每频道 pts
}
pub struct DcOption {          // grammers_session::types::DcOption，非 TL 的 DcOption
    pub id: i32,
    pub ipv4: SocketAddrV4,    // 注意：非 Option，v4/v6 都必须有值
    pub ipv6: SocketAddrV6,
    pub auth_key: Option<[u8; 256]>,
}
pub enum PeerInfo {
    User { id: i64, auth: Option<PeerAuth>, bot: Option<bool>, is_self: Option<bool> },
    Chat { id: i64 },
    Channel { id: i64, auth: Option<PeerAuth>, kind: Option<ChannelKind> },
}
```

- `SessionData::default()` 已预填 5 个已知生产 DC 的地址（auth_key 全 None）、空 peer 缓存、空 updates_state——导入外部 key 时在 default 上改 home_dc + 对应 DC 的 auth_key 即可，不必自己拼 DC 地址表。
- 转换：`MemorySession::from(data)`；写入任意存储 `data.import_to(&session).await`；从现有存储导出有对应的 `From` 实现。
- ⚠️ `SessionData`/`DcOption` 的 `Debug` 会打印原始 auth key，禁止 `{:?}` 打日志。

## 10. teleproto / Telethon StringSession → grammers 转换

### 10.1 两种字符串格式（同为 "1" 前缀，布局不同）

Telethon（Python）`StringSession`：

```
"1" + urlsafe_b64( dc_id:u8 ‖ ip:4|16 字节 ‖ port:u16 BE ‖ auth_key:256 字节 )
IPv4 时总长 353 字符（含前缀），IPv6 时 425 字符
```

teleproto / GramJS `StringSession`（teleproto 保持 GramJS 线格式不变）：

```
"1" + base64( dc_id:u8 ‖ addr_len:i16 BE ‖ address:addr_len 字节(ASCII 的 IP 或主机名) ‖ port:i16 BE ‖ auth_key:256 字节 )
```

区分方法：解码后看总长与第二字段——Telethon IPv4 解码后恰 263 字节且无长度字段；GramJS 布局在 offset 1..3 是地址长度、且 `1+2+addr_len+2+256 == 总长`。teleproto 自己的 reader 也兼容 Telethon IPv4 编码。base64 字母表两边不完全一致（urlsafe vs 标准），解码时两种都接受、padding 可有可无。

两者共同点：只含 **home DC + 该 DC 地址 + 256 字节 auth key**；不含 api_id/hash、user id、peer 缓存（access_hash）、updates 状态（pts/qts/seq）。

### 10.2 能否转换：能，auth key 是跨库通用的

auth key 是 MTProto 层凭证，与库无关。构造 SessionData 即可：

```rust
use grammers_session::SessionData;
use grammers_session::storages::MemorySession;
use std::net::SocketAddrV4;

fn session_data_from_string_session(dc_id: i32, addr: SocketAddrV4, auth_key: [u8; 256])
    -> SessionData
{
    let mut data = SessionData::default(); // 已含 5 个 DC 的 v4/v6 地址
    data.home_dc = dc_id;
    if let Some(opt) = data.dc_options.get_mut(&dc_id) {
        opt.ipv4 = addr;                    // 用字符串里带的地址覆盖（也可保留默认）
        opt.auth_key = Some(auth_key);
    }
    // peer_infos 留空、updates_state 留默认（空）
    data
}

let session = Arc::new(MemorySession::from(data));
// 或先 import_to SqliteSession 再长期用；之后照 §1 建 pool，is_authorized() 验证，
// 不要再 bot_sign_in/sign_in。
```

地址是主机名（如 `venus.web.telegram.org`）或 IPv6 时：DcOption 的 ipv4/ipv6 字段都必填，索性保留 `SessionData::default()` 里该 DC 的官方地址、只填 auth_key，字符串里的地址仅作参考——DC 地址以服务端 config 为准，连接后 pool 会更新。

### 10.3 转换的代价与风险（必须处理）

1. **peer 缓存全丢**：所有 access_hash 没了。启动后需 `get_me()` + （user 账号）`iter_dialogs()` 重建；bot 账号无 dialogs，只能靠后续 update 逐步缓存，冷启动期对未见过的 channel/user 主动发消息可能失败。Musegram 若在 teleproto 侧另有实体缓存表，可把 (bare id, access_hash, kind) 逐条转成 `PeerInfo` 填进 `peer_infos` 一并导入——这是唯一能保住冷启动可用性的办法。
2. **updates 状态为空**：首次 `stream_updates` 会拉当前 state，离线期间的更新靠 catch-up/difference 补，补不回的（太久）即丢；插件若依赖"不漏消息"需接受这一窗口，或切换前先在旧端排空。
3. **同一 auth key 不能两处同时在线**：teleproto 与 grammers 同时用同一 session 连接会触发 `AUTH_KEY_DUPLICATED`（406），key 被永久作废。切换必须是停旧起新、单活；也不要拿生产 session 做并行 A/B 测试。
4. **指纹变化**：initConnection 的 device/app/lang 参数与 teleproto 时不同（且 grammers 无 lang_pack/params），服务端看到的是"同一授权换了设备描述"。尽量把 ConnectionParams 设成与旧端一致的 device_model/system_version/app_version/lang_code，降低风控概率；api_id 保持同一个。
5. **其他 DC 的 key 没有**：字符串只有 home DC key，媒体等跨 DC 操作首次会走 auth 迁移重新协商，属正常现象，之后会缓存进 session。
6. 反向转换（grammers → StringSession）同样可行：取 `dc_options[home_dc].auth_key` + 地址按上面布局编码；但 peer/updates 状态同样会丢。

## 11. 对 Musegram 转写的直接提示

- 插件体系若大量用 raw TL + Raw update，grammers 高层 API 覆盖面（8 种 typed update、有限的方法集）意味着 Raw 分发 + raw invoke 适配层是核心工作量，高层方法只够做消息收发等主干。
- layer 落后（234/237 vs 现 238）需逐项核对插件用到的 TL 方法/字段在 grammers schema 里是否存在；不存在的只能等上游升级或 fork grammers-tl-types 补 schema。
- session 单活约束（§10.3-3）决定切换方案：导入 key 后旧 teleproto 进程必须先停；回滚同理。
- 内存：512MB 目标下 SqliteSession + pool 本身开销小，主要成本在插件与媒体缓冲；`iter_download` 分块避免整文件进内存。

## 数据源

- https://docs.rs/grammers-client/latest/grammers_client/ （0.12.0，Client 方法与示例）
- https://docs.rs/crate/grammers-client/latest/source/examples/inline-pagination.rs （SenderPool/stream_updates/bot_sign_in 完整示例）
- https://docs.rs/crate/grammers-client/latest/source/Cargo.toml （版本与依赖）
- https://docs.rs/grammers-session/latest/grammers_session/ 及 https://docs.rs/grammers-session/latest/src/grammers_session/peer.rs.html （SessionData/PeerId/PeerInfo）
- https://docs.rs/opentele2-grammers/latest/src/opentele2_grammers/lib.rs.html （SessionData 构造实证，基于 0.11，结构与 0.12 一致）
- https://github.com/LonamiWebs/Telethon/blob/v1/telethon/sessions/string.py （Telethon StringSession 布局）
- https://docs.teleproto.dev/sessions 与 https://ref.teleproto.dev/classes/sessions.StringSession.html （teleproto StringSession，兼容 GramJS 与 Telethon IPv4 编码）
- https://opentele2.github.io/concepts/sessions/ （各格式所含字段对照）
