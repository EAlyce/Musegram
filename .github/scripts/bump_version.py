#!/usr/bin/env python3
"""SemVer 版本号递增（业界专业方案，https://semver.org）。

规则：
- 每位不设上限：1.9.0 的下一 minor 版为 1.10.0。
- 升位由提交类型决定（Conventional Commits）：
  - 破坏性变更（提交信息含 "BREAKING CHANGE:"，或类型带 "!"，
    如 feat!: / fix(scope)!:）升 major，minor、patch 归零；
  - 新功能（feat: / feat(scope):）升 minor，patch 归零；
  - 其余（fix / perf / refactor / docs / chore 等）升 patch。
- 0.x 阶段（初始开发，API 未稳定）按 SemVer 惯例：
  破坏性变更升 minor，新功能升 minor，其余升 patch；不自动升到 1.0.0，
  1.0.0 由人工在 package.json 中设定。

用法：
  bump_version.py <x.y.z> [--level patch|minor|major]
      按指定级别递增（默认 patch）
  bump_version.py --check <x.y.z>
      仅校验格式，合法时原样输出
  bump_version.py --from-commits <x.y.z> <commits文件>
      从提交记录判定升位级别后递增。文件格式：每条记录以 \\x1e 分隔，
      记录内作者与完整提交信息以 \\x1f 分隔（git log --pretty=format:'%an%x1f%B%x1e'）。
      github-actions 的提交与含 [skip ci] 的提交不参与判定。
  bump_version.py --next <package.json版本> <最新标签版本> <commits文件>
      package.json 版本高于最新标签时直接采用（人工升版）；
      否则以最新标签为基准按提交类型递增。
"""
import re
import sys

VERSION_RE = re.compile(r"(\d+)\.(\d+)\.(\d+)")
BREAKING_RE = re.compile(r"^[a-zA-Z]+(\([^)]*\))?!:", re.M)
BREAKING_FOOTER_RE = re.compile(r"^BREAKING[ -]CHANGE:", re.M)
FEAT_RE = re.compile(r"^feat(\([^)]*\))?:", re.M)


def parse(version):
    m = VERSION_RE.fullmatch(version.strip().lstrip("v"))
    if not m:
        sys.exit(f"版本号格式不合法: {version!r}，应为 x.y.z")
    return tuple(int(x) for x in m.groups())


def bump(version, level="patch"):
    major, minor, patch = parse(version)
    if level == "major":
        # 0.x 阶段破坏性变更只升 minor，不自动进入 1.0.0
        if major == 0:
            return f"0.{minor + 1}.0"
        return f"{major + 1}.0.0"
    if level == "minor":
        return f"{major}.{minor + 1}.0"
    if level == "patch":
        return f"{major}.{minor}.{patch + 1}"
    sys.exit(f"未知升位级别: {level!r}，应为 patch/minor/major")


def level_from_commits(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        raw = f.read()
    level = "patch"
    for record in raw.split("\x1e"):
        if not record.strip():
            continue
        author, _, message = record.partition("\x1f")
        if "github-actions" in author or "[skip ci]" in message:
            continue
        subject = message.strip().splitlines()[0] if message.strip() else ""
        if BREAKING_RE.match(subject) or BREAKING_FOOTER_RE.search(message):
            return "major"
        if FEAT_RE.match(subject):
            level = "minor"
    return level


if __name__ == "__main__":
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--check":
        print(".".join(str(p) for p in parse(args[1])))
    elif len(args) == 3 and args[0] == "--from-commits":
        print(bump(args[1], level_from_commits(args[2])))
    elif len(args) == 4 and args[0] == "--next":
        pkg, latest = parse(args[1]), parse(args[2])
        if pkg > latest:
            print(".".join(str(p) for p in pkg))
        else:
            print(bump(args[2], level_from_commits(args[3])))
    elif len(args) == 1:
        print(bump(args[0]))
    elif len(args) == 3 and args[1] == "--level":
        print(bump(args[0], args[2]))
    else:
        sys.exit(__doc__)
