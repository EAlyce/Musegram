#!/usr/bin/env bash
# TeleBox one-click install: Node 24 + clone + npm install + config template + pm2
set -euo pipefail
REPO_URL="https://github.com/EAlyce/telebox.git"
INSTALL_DIR="${TELEBOX_DIR:-$HOME/telebox}"

need_node() {
  if ! command -v node >/dev/null 2>&1; then return 0; fi
  local major
  major="$(node -p 'process.versions.node.split(".")[0]')"
  [ "$major" != "24" ]
}
if need_node; then
  echo "==> Installing Node.js 24 (NodeSource)"
  if command -v apt-get >/dev/null 2>&1; then
    curl -fsSL https://deb.nodesource.com/setup_24.x | sudo -E bash -
    sudo apt-get install -y nodejs
  else
    echo "Please install Node.js 24 manually: https://nodejs.org/" >&2; exit 1
  fi
fi
echo "==> Node $(node -v)"

if [ -f "./package.json" ] && grep -q '"name": "telebox"' ./package.json; then
  INSTALL_DIR="$(pwd)"
  echo "==> Already in telebox repo: $INSTALL_DIR"
elif [ -d "$INSTALL_DIR/.git" ]; then
  echo "==> Updating $INSTALL_DIR"
  git -C "$INSTALL_DIR" pull --ff-only || true
else
  echo "==> Cloning $REPO_URL -> $INSTALL_DIR"
  git clone "$REPO_URL" "$INSTALL_DIR"
fi
cd "$INSTALL_DIR"

echo "==> npm install"
npm install

if [ ! -f config.json ]; then
  cat > config.json <<'JSON'
{
  "api_id": 12345678,
  "api_hash": "your_api_hash_here",
  "session": ""
}
JSON
  echo "==> Created config.json template. Fill in api_id/api_hash from https://my.telegram.org"
fi
[ -f .env ] || cp .env-sample .env 2>/dev/null || true
mkdir -p plugins assets temp logs

echo "==> Done. Start with: cd $INSTALL_DIR && npm start"
echo "    Or with pm2:  npm i -g pm2 && pm2 start ecosystem.config.js"
echo "    Plugins: copy .ts files from https://github.com/EAlyce/telebox-plugins into plugins/"
