#!/usr/bin/env bash
set -euo pipefail
REPO="EAlyce/Musegram"
DIR="${MUSEGRAM_HOME:-$HOME/musegram}"
mkdir -p "$DIR"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) ASSET="musegram-linux-x86_64" ;;
  aarch64|arm64) ASSET="musegram-linux-aarch64" ;;
  *) echo "不支持的架构: $ARCH" >&2; exit 1 ;;
esac
echo "下载 Musegram ($ASSET) ..."
curl -fL "https://github.com/$REPO/releases/latest/download/$ASSET" -o "$DIR/musegram.tmp"
chmod +x "$DIR/musegram.tmp"
mv "$DIR/musegram.tmp" "$DIR/musegram"
if [ ! -f "$DIR/config.json" ]; then
  printf '请输入 API_ID: '; read -r API_ID
  printf '请输入 API_HASH: '; read -r API_HASH
  printf '{"api_id":%s,"api_hash":"%s"}\n' "$API_ID" "$API_HASH" > "$DIR/config.json"
  chmod 600 "$DIR/config.json"
fi
if command -v systemctl >/dev/null 2>&1 && [ "$(id -u)" = "0" ]; then
  cat > /etc/systemd/system/musegram.service <<UNIT
[Unit]
Description=Musegram
After=network-online.target
[Service]
WorkingDirectory=$DIR
Environment=MUSEGRAM_HOME=$DIR
ExecStart=$DIR/musegram
Restart=always
RestartSec=0
[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable --now musegram
  echo "已通过 systemd 启动: systemctl status musegram"
else
  echo "无 systemd/root，手动启动: cd $DIR && ./musegram"
fi
echo "首次登录: 按终端提示输入手机号与验证码。"
