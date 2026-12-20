#!/usr/bin/env python3
"""版本号进位规则：前两位（major、minor）最大 9，末位（patch）最大 99。

递增算法：patch + 1；patch 超过 99 则归 0、minor + 1；
minor 超过 9 则归 0、major + 1；major 超过 9 即封顶报错。
例：0.2.11 -> 0.2.12，0.2.99 -> 0.3.0，0.9.99 -> 1.0.0，9.9.99 封顶。

用法：
  bump_version.py <x.y.z>          输出递增后的版本号
  bump_version.py --check <x.y.z>  仅校验是否符合上限规则，合法时原样输出
"""
import re
import sys

LIMITS = (9, 9, 99)


def parse(version):
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", version.strip().lstrip("v"))
    if not m:
        sys.exit(f"版本号格式不合法: {version!r}，应为 x.y.z")
    parts = tuple(int(x) for x in m.groups())
    if any(p > limit for p, limit in zip(parts, LIMITS)):
        sys.exit(
            f"版本号超出上限: {version}（major/minor 最大 9，patch 最大 99）"
        )
    return parts


def bump(version):
    major, minor, patch = parse(version)
    patch += 1
    if patch > 99:
        patch = 0
        minor += 1
        if minor > 9:
            minor = 0
            major += 1
            if major > 9:
                sys.exit("版本号已达上限 9.9.99，无法继续递增，请人工处理。")
    return f"{major}.{minor}.{patch}"


if __name__ == "__main__":
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--check":
        print(".".join(str(p) for p in parse(args[1])))
    elif len(args) == 1:
        print(bump(args[0]))
    else:
        sys.exit(__doc__)
