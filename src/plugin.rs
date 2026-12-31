use crate::store::Store;
use async_trait::async_trait;
use grammers_client::message::Message;
use grammers_client::Client;
use std::sync::Arc;

#[derive(Clone)]
pub struct Ctx {
    pub client: Client,
    pub store: Store,
    pub me_id: i64,
    pub root: std::path::PathBuf,
    pub http: reqwest::Client,
}
impl Ctx {
    pub async fn reply(&self, msg: &Message, text: &str) -> anyhow::Result<Message> {
        Ok(msg.reply(text).await?)
    }
    pub async fn edit_or_reply(&self, msg: &Message, text: &str) -> anyhow::Result<()> {
        if msg.outgoing() && msg.edit(text).await.is_ok() { return Ok(()); }
        msg.reply(text).await?;
        Ok(())
    }
}

pub struct Cmd<'a> {
    pub name: &'a str,
    pub args: &'a str,
    pub msg: &'a Message,
}

#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn desc(&self) -> &'static str { "" }
    fn commands(&self) -> &'static [&'static str] { &[] }
    fn alias(&self) -> Option<&'static str> { None }
    fn builtin(&self) -> bool { false }
    fn help(&self) -> String { format!(".{} {}", self.name(), self.desc()) }
    async fn on_command(&self, _ctx: &Ctx, _cmd: Cmd<'_>) -> anyhow::Result<()> { Ok(()) }
    async fn on_message(&self, _ctx: &Ctx, _msg: &Message) -> anyhow::Result<()> { Ok(()) }
    async fn on_start(&self, _ctx: &Ctx) -> anyhow::Result<()> { Ok(()) }
}

pub struct Registry { pub plugins: Vec<Arc<dyn Plugin>> }
impl Registry {
    pub fn find_command(&self, name: &str) -> Option<Arc<dyn Plugin>> {
        self.plugins.iter().find(|p| p.commands().contains(&name) || p.alias() == Some(name) || p.name() == name).cloned()
    }
    pub fn names(&self) -> Vec<&'static str> { self.plugins.iter().map(|p| p.name()).collect() }
}
