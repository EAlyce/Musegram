# Rust 插件 API（转写约定）
文件放 src/plugins/<group>.rs，导出 `pub fn plugins() -> Vec<Arc<dyn Plugin>>`。不要改 mod.rs/main.rs/Cargo.toml。
use crate::plugin::{Plugin, Ctx, Cmd}; use async_trait::async_trait; use std::sync::Arc;
trait: name(), desc(), commands() 静态切片, alias(), builtin(), help(), on_command(ctx, cmd), on_message(ctx,msg), on_start(ctx)
Ctx { client: grammers_client::Client, store: Store, me_id: i64, root: PathBuf, http: reqwest::Client }
Ctx::reply(msg,text), edit_or_reply(msg,text)
Store: get(rel)->Value, set(rel,Value), update(rel,|v|{}), 路径如 "assets/aban/panel_config.json"（自动转 .jsonl 兼容旧数据）
Message: text(), id(), outgoing(), peer_id(), sender_id(), peer(), sender(), reply(text), edit(text), delete(), forward_to(peer_ref), download_media(path), media(), reply_to_message_id(), get_reply(), date()
Client: send_message(peer_ref, text/InputMessage), edit_message, delete_messages, forward_messages, get_me(), resolve_username(name), iter_dialogs(), invoke(tl::functions::...), upload_file(path), download_media(media,path), iter_messages(peer), get_messages_by_id
tl 类型: grammers_client::tl::{functions, types, enums}
Peer: id()->PeerId(bare_id_unchecked()), name(), to_ref().await
命令身份已由核心保证只有主人 ID 触发 on_command；on_message 收到全部消息，自己判断 sender。
外部命令用 tokio::process::Command；HTTP 用 ctx.http。
语义对齐 TS 原版：读 ~/workspace/musegram-current 对应文件（只用 read 看文本，禁止在该目录运行命令/复制文件）。命令名/别名/子命令/数据文件路径与原版一致。做不到的部分在代码里返回明确错误，不要假装成功。
