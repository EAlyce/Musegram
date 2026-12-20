#!/usr/bin/env python3
"""Generate release notes from git log range."""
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
    ("feat", "新增功能", ""),
    ("fix", "问题修复", ""),
    ("refactor", "优化改进", ""),
    ("remove", "删除与回退", ""),
    ("docs", "文档更新", ""),
    ("other", "其他变更", ""),
]

# 常见英文提交描述的中文表述
PHRASES = [
    ("drop alert plugin via public email/ntfy push", "新增连接状态监测插件，连接中断时通过邮件或 ntfy 发送通知"),
    ("reject strangers with no common group (reply, report, block)", "无共同群组的陌生用户私聊将被回复拒绝，并自动举报与拉黑"),
    ("report spam on ban/sb/kick/mute before acting", "封禁操作执行前先行举报骚扰广告"),
    ("only ban/sb report spam, kick/mute do not", "举报功能仅适用于 ban 与 sb 命令，kick 与 mute 不执行举报"),
    ("show report status in basic-group ban result too", "普通群组封禁结果中同步注明举报状态"),
    ("normalize corrupted list data so listener does not crash", "修复私聊验证数据异常导致监听中断的问题"),
    (".cximg help shows help instead of generating", ".cximg help 改为显示帮助信息，不再触发图像生成"),
    ("remove paolu plugin (dangerous mass delete/mute)", "移除 paolu 插件"),
    ("use shared tgApi reportSpam", "插件 aban 的举报功能改用底层统一封装"),
    ("add tgApi shared helpers (flood retry, resolve, report, block, common chats, edit result)",
     "新增底层统一 API 封装，涵盖限流重试、用户解析、举报、拉黑与共同群组查询"),
    ("add getFullUser/getParticipant/editBanned/setArchived/setMuted wrappers",
     "补齐常用官方 API 封装，涵盖用户信息、成员查询、封禁、归档与静音"),
    ("InputNotifyPeer type cast", "修复静音封装的类型定义"),
    ("restore original help style, keep other system command optimizations", ".help 恢复原有样式，其余系统命令优化予以保留"),
    ("categorized help with search/pagination, system command help consistency", "补齐系统命令帮助信息（alias、loglevel、exec 等）"),
    ("help command usage", "补充 .help 使用说明"),
    ("ask about watchdog drop alerts, document watchdog", "安装流程新增连接中断通知选项，可填写通知邮箱"),
    ("red ACTION REQUIRED summary after install (watchdog activation, ntfy, login)",
     "安装完成后以红色文本列明待完成事项（邮件激活、ntfy 订阅、账号登录）"),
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
    out.append(f"本版本包含 {len(commits)} 项变更，分类如下。提交明细见文末折叠区。")
else:
    out.append("本版本无功能变更。")
out.append("")
for key, title, intro in CATS:
    items = grouped[key]
    if not items:
        continue
    out += [f"### {title}", ""]
    for text, c in items:
        out.append(f"- {text}（`{c['short']}`）")
    out.append("")
out += ["<details>", "<summary>提交明细</summary>", ""]
for c in commits:
    out.append(f"#### {c['subject']}")
    out.append("")
    out.append(f"- 提交：`{c['short']}`，作者 {c['author']}，时间 {c['date']}")
    if c["body"]:
        out += ["", c["body"]]
    if c["stat"]:
        out += ["", "```", c["stat"], "```"]
    out.append("")
out += ["</details>", "", "---", "源码包为 GitHub 自动生成的 Source code（zip / tar.gz）。"]
print("\n".join(out))
