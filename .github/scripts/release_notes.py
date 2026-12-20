#!/usr/bin/env python3
"""Generate human-friendly release notes from git log range."""
import subprocess, sys, re

new_tag, latest, rng = sys.argv[1], sys.argv[2], sys.argv[3]

def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()

shas = [s for s in git("log", rng, "--pretty=format:%H", "--reverse").splitlines() if s]
commits = []
for sha in shas:
    subject = git("log", "-1", "--pretty=format:%s", sha)
    if "[skip ci]" in subject:
        continue
    author = git("log", "-1", "--pretty=format:%an", sha)
    if author == "github-actions":
        continue
    commits.append({
        "sha": sha, "short": git("log", "-1", "--pretty=format:%h", sha),
        "subject": subject, "author": author,
        "date": git("log", "-1", "--pretty=format:%ad", "--date=format:%Y-%m-%d %H:%M", sha),
        "body": git("log", "-1", "--pretty=format:%b", sha),
        "stat": git("show", "--stat", "--format=", sha),
    })

CATS = [
    ("feat", "✨ 新增功能", "这次新加了这些："),
    ("fix", "🐛 问题修复", "修好了这些毛病："),
    ("refactor", "🔧 优化改进", "用起来更顺手的地方："),
    ("remove", "🗑️ 删除与回退", "拿掉或恢复了这些："),
    ("docs", "📝 文档更新", "说明文档补齐了："),
    ("other", "📌 其他更新", "还有这些小调整："),
]

# 常见英文提交描述 → 人话
PHRASES = [
    ("drop alert plugin via public email/ntfy push", "新增掉线看门狗：掉线自动发邮件/ntfy 推送提醒"),
    ("reject strangers with no common group (reply, report, block)", "无共同群的陌生人私聊会被回复拒绝，并自动举报拉黑"),
    ("report spam on ban/sb/kick/mute before acting", "封禁前先举报骚扰广告"),
    ("only ban/sb report spam, kick/mute do not", "只有 ban/sb 会举报，kick/mute 不举报"),
    ("show report status in basic-group ban result too", "普通群封禁结果也会写明举报成功还是失败"),
    ("normalize corrupted list data so listener does not crash", "私聊验证数据损坏不再导致监听崩溃放行广告"),
    (".cximg help shows help instead of generating", ".cximg help 现在显示帮助，不再误生图"),
    ("remove paolu plugin (dangerous mass delete/mute)", "删除一键跑路插件（太危险）"),
    ("use shared tgApi reportSpam", "aban 举报改用底层统一封装，更稳"),
    ("add tgApi shared helpers (flood retry, resolve, report, block, common chats, edit result)",
     "底层新增统一 API 封装：限流重试、用户解析、举报拉黑、共同群查询"),
    ("add getFullUser/getParticipant/editBanned/setArchived/setMuted wrappers",
     "底层补齐常用官方 API 封装（用户信息、成员、封禁、归档、静音）"),
    ("InputNotifyPeer type cast", "修复静音封装的类型问题"),
    ("restore original help style, keep other system command optimizations", ".help 恢复原来的样式，其他系统命令优化保留"),
    ("categorized help with search/pagination, system command help consistency", "系统命令帮助补齐（alias/loglevel/exec 等）"),
    ("help command usage", "补 .help 使用说明"),
    ("ask about watchdog drop alerts, document watchdog", "安装时可选择开启掉线推送，填邮箱即可"),
    ("red ACTION REQUIRED summary after install (watchdog activation, ntfy, login)",
     "安装完成后红字提醒必做动作（激活邮件、订阅 ntfy、登录）"),
]

def humanize(subject):
    m = re.match(r"^(\w+)(?:\(([^)]+)\))?:\s*(.*)$", subject)
    typ, scope, text = (m.group(1).lower(), m.group(2), m.group(3)) if m else ("other", None, subject)
    if subject.lower().startswith("remove "):
        typ = "remove"
    if typ == "revert":
        typ = "remove"
    if typ in ("perf", "chore", "style", "build", "ci", "install"):
        typ = "refactor" if typ != "install" else "feat"
    if typ not in dict((c[0], c) for c in CATS):
        typ = "other"
    for en, zh in PHRASES:
        if en in text or en in subject:
            text = zh
            break
    else:
        # 去掉英文动词前缀的僵硬感，保留原意
        text = re.sub(r"^(add|update|improve|optimize)\s+", "", text, flags=re.I)
        if scope and scope not in text:
            text = f"{scope}：{text}"
    return typ, text[0].upper() + text[1:] if text else subject

grouped = {c[0]: [] for c in CATS}
for c in commits:
    typ, text = humanize(c["subject"])
    grouped[typ].append((text, c))

out = [f"## {new_tag} 更新日志", ""]
if commits:
    out.append(f"这一版一共 {len(commits)} 处改动，挑重点说人话版在下面，细节折叠在最后。")
else:
    out.append("这一版没有新的功能改动。")
out.append("")
for key, title, intro in CATS:
    items = grouped[key]
    if not items:
        continue
    out += [f"### {title}", "", intro, ""]
    for text, c in items:
        out.append(f"- {text}（`{c['short']}`）")
    out.append("")
out += ["<details>", "<summary>提交细节（哈希、作者、改动文件）</summary>", ""]
for c in commits:
    out.append(f"#### {c['subject']}")
    out.append("")
    out.append(f"- 提交：`{c['short']}`，作者 {c['author']}，时间 {c['date']}")
    if c["body"]:
        out += ["", c["body"]]
    if c["stat"]:
        out += ["", "```", c["stat"], "```"]
    out.append("")
out += ["</details>", "", "---", "源码包使用 GitHub 自动生成的 Source code (zip / tar.gz)，下载解压即可。"]
print("\n".join(out))
