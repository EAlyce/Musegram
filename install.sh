#!/usr/bin/env bash
# Musegram one-click install: Node 24 + pnpm + clone (single repo, includes all
# official plugins in plugins-available/, disabled by default) + pnpm install
# + config template + systemd service
set -euo pipefail
REPO_URL="https://github.com/EAlyce/Musegram.git"
INSTALL_DIR="${MUSEGRAM_DIR:-$HOME/musegram}"

SESSION_FILE="${MUSEGRAM_SESSION_FILE:-}"
VERSION="${MUSEGRAM_VERSION:-}"
SESSION_IMPORTED=0
CONFIG_TEMPLATE=0
WATCHDOG_ENABLED=0
WATCHDOG_NTFY="${MUSEGRAM_WATCHDOG_NTFY:-}"
while [ $# -gt 0 ]; do
  case "$1" in
    --session-file)
      [ $# -ge 2 ] || { echo "--session-file needs a path" >&2; exit 1; }
      SESSION_FILE="$2"; shift 2 ;;
    --session-file=*)
      SESSION_FILE="${1#--session-file=}"; shift ;;
    --version)
      [ $# -ge 2 ] || { echo "--version needs a version (x.x.x)" >&2; exit 1; }
      VERSION="$2"; shift 2 ;;
    --version=*)
      VERSION="${1#--version=}"; shift ;;
    -h|--help)
      echo "Usage: install.sh [--session-file <path>] [--version <x.x.x>]"
      echo "  --session-file  Import login session from a file: either a"
      echo "                  config.json containing api_id/api_hash/session,"
      echo "                  or a text file containing only the session string."
      echo "  --version       Install a specific release version (x.x.x, e.g."
      echo "                  0.3.0; a leading v is accepted). Default: latest."
      echo "                  Without --version, interactive installs list the"
      echo "                  available releases and let you pick one."
      echo "                  Env: MUSEGRAM_SESSION_FILE, MUSEGRAM_VERSION,"
      echo "                       MUSEGRAM_DIR"
      exit 0 ;;
    *) echo "Unknown argument: $1" >&2; exit 1 ;;
  esac
done

# Normalize + validate the requested version (empty = latest).
normalize_version() {
  local v="${1#v}"
  if ! printf '%s' "$v" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    echo "Invalid version: $1 (expected x.x.x, e.g. 0.3.0)" >&2
    exit 1
  fi
  printf '%s' "$v"
}
if [ -n "$VERSION" ]; then
  VERSION="$(normalize_version "$VERSION")"
fi

# Interactive version picker: only when no --version / MUSEGRAM_VERSION was
# given and stdin is a terminal. Lists GitHub Releases (newest first, the
# first entry is the latest), Enter picks latest, a number picks from the
# list, or type a version x.x.x manually.
if [ -z "$VERSION" ] && [ -t 0 ]; then
  RELEASE_TAGS=""
  if command -v curl >/dev/null 2>&1; then
    RELEASE_TAGS="$(curl -fsSL -m 15 \
      "https://api.github.com/repos/EAlyce/Musegram/releases?per_page=10" \
      2>/dev/null | grep -o '"tag_name"[[:space:]]*:[[:space:]]*"v[0-9][^"]*"' \
      | sed -E 's/.*"(v[0-9][^"]*)"/\1/' || true)"
  fi
  if [ -n "$RELEASE_TAGS" ]; then
    echo "Available Musegram versions (GitHub Releases):"
    IDX=0
    while IFS= read -r TAG; do
      [ -n "$TAG" ] || continue
      IDX=$((IDX + 1))
      if [ "$IDX" -eq 1 ]; then
        echo "  $IDX) ${TAG#v} (latest)"
      else
        echo "  $IDX) ${TAG#v}"
      fi
    done <<EOF_TAGS
$RELEASE_TAGS
EOF_TAGS
    printf "Select version [Enter = latest, number from list, or type x.x.x]: "
    read -r VERSION_ANSWER || VERSION_ANSWER=""
    VERSION_ANSWER="$(printf '%s' "$VERSION_ANSWER" | tr -d '[:space:]')"
    if [ -n "$VERSION_ANSWER" ]; then
      if printf '%s' "$VERSION_ANSWER" | grep -Eq '^[0-9]+$'; then
        PICKED="$(printf '%s\n' "$RELEASE_TAGS" | sed -n "${VERSION_ANSWER}p")"
        if [ -z "$PICKED" ]; then
          echo "No such entry in the version list: $VERSION_ANSWER" >&2
          exit 1
        fi
        VERSION="$(normalize_version "$PICKED")"
      else
        VERSION="$(normalize_version "$VERSION_ANSWER")"
      fi
    fi
  else
    printf "Version to install [Enter = latest, or type x.x.x]: "
    read -r VERSION_ANSWER || VERSION_ANSWER=""
    VERSION_ANSWER="$(printf '%s' "$VERSION_ANSWER" | tr -d '[:space:]')"
    if [ -n "$VERSION_ANSWER" ]; then
      VERSION="$(normalize_version "$VERSION_ANSWER")"
    fi
  fi
fi
if [ -n "$VERSION" ]; then
  echo "==> Version: $VERSION"
else
  echo "==> Version: latest"
fi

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

# Check out the requested release tag inside $INSTALL_DIR (empty = latest,
# i.e. stay on / fast-forward the default branch).
checkout_version() {
  if [ -z "$VERSION" ]; then
    return 0
  fi
  git -C "$INSTALL_DIR" fetch --tags --quiet origin || true
  if ! git -C "$INSTALL_DIR" rev-parse -q --verify "refs/tags/v$VERSION^{commit}" >/dev/null; then
    echo "Version v$VERSION not found. Available releases:" >&2
    git -C "$INSTALL_DIR" tag --sort=-v:refname | head -10 >&2
    exit 1
  fi
  echo "==> Checking out v$VERSION"
  git -C "$INSTALL_DIR" checkout -q "v$VERSION"
}

if [ -f "./package.json" ] && grep -q '"name": "musegram"' ./package.json; then
  INSTALL_DIR="$(pwd)"
  echo "==> Already in Musegram repo: $INSTALL_DIR"
  checkout_version
elif [ -d "$INSTALL_DIR/.git" ]; then
  echo "==> Updating $INSTALL_DIR"
  if [ -n "$VERSION" ]; then
    checkout_version
  else
    # Back on the default branch when a previous pinned install left a
    # detached HEAD, then fast-forward to latest.
    git -C "$INSTALL_DIR" checkout -q main 2>/dev/null || true
    git -C "$INSTALL_DIR" pull --ff-only || true
  fi
else
  echo "==> Cloning $REPO_URL -> $INSTALL_DIR"
  git clone "$REPO_URL" "$INSTALL_DIR"
  checkout_version
fi
cd "$INSTALL_DIR"
echo "==> Installing Musegram ${VERSION:-$(node -p "require('./package.json').version" 2>/dev/null || echo latest)}"

if ! command -v pnpm >/dev/null 2>&1; then
  echo "==> Installing pnpm (corepack)"
  if command -v corepack >/dev/null 2>&1; then
    corepack enable pnpm 2>/dev/null || corepack enable
    corepack prepare pnpm@11.8.0 --activate 2>/dev/null || true
  fi
  if ! command -v pnpm >/dev/null 2>&1; then
    echo "pnpm is required but corepack could not provide it." >&2
    echo "Install pnpm 11.8.0 manually (https://pnpm.io/installation), then re-run this script." >&2
    exit 1
  fi
fi
echo "==> pnpm $(pnpm -v)"
echo "==> pnpm install --prod (runtime dependencies only)"
if [ -f pnpm-lock.yaml ]; then
  pnpm install --prod --frozen-lockfile
else
  pnpm install --prod
fi
echo "==> precompile plugins (first-load zero transpile)"
node scripts/precompile-plugins.cjs || true

# --- session import (optional) ---
if [ -z "$SESSION_FILE" ] && [ -t 0 ]; then
  printf "Import an existing login session? Enter session file path (config.json or session string file), or press Enter to skip: "
  read -r SESSION_FILE || SESSION_FILE=""
fi
if [ -n "$SESSION_FILE" ]; then
  if [ ! -f "$SESSION_FILE" ]; then
    echo "Session file not found: $SESSION_FILE" >&2; exit 1
  fi
  SESSION_IMPORTED=1
  echo "==> Importing session from $SESSION_FILE"
  SESSION_FILE="$SESSION_FILE" node <<'NODE'
const fs = require("fs");
const src = process.env.SESSION_FILE;
const raw = fs.readFileSync(src, "utf8").trim();
if (!raw) { console.error("Session file is empty: " + src); process.exit(1); }
let cfg = {};
try { cfg = JSON.parse(raw); } catch { cfg = { session: raw }; }
if (!cfg.session || typeof cfg.session !== "string" || !cfg.session.trim()) {
  console.error("No session string found in: " + src); process.exit(1);
}
let existing = {};
try { existing = JSON.parse(fs.readFileSync("config.json", "utf8")); } catch {}
const out = {
  api_id: cfg.api_id ?? existing.api_id ?? 12345678,
  api_hash: cfg.api_hash ?? existing.api_hash ?? "your_api_hash_here",
  session: cfg.session.trim(),
};
fs.writeFileSync("config.json", JSON.stringify(out, null, 2) + "\n", { mode: 0o600 });
fs.chmodSync("config.json", 0o600);
console.log("==> config.json written from session file (api_id/api_hash/session imported)");
NODE
elif [ ! -f config.json ]; then
  cat > config.json <<'JSON'
{
  "api_id": 12345678,
  "api_hash": "your_api_hash_here",
  "session": ""
}
JSON
  chmod 600 config.json
  CONFIG_TEMPLATE=1
  echo "==> Created config.json template. Fill in api_id/api_hash from https://my.telegram.org"
fi
[ -f .env ] || cp .env-sample .env 2>/dev/null || true
mkdir -p plugins plugins-available plugins-disabled backups/third-party assets temp logs


# --- watchdog drop alert (optional) ---
# Ask whether to enable drop alerts. Interactive only; Enter/no skips.
# Non-interactive: set MUSEGRAM_WATCHDOG_EMAIL to enable with that email.
WATCHDOG_EMAIL="${MUSEGRAM_WATCHDOG_EMAIL:-}"
if [ -z "$WATCHDOG_EMAIL" ] && [ -t 0 ]; then
  printf "Enable Musegram drop alerts (watchdog)? [y/N]: "
  read -r WD_ANSWER || WD_ANSWER=""
  case "$WD_ANSWER" in
    y|Y|yes|YES)
      printf "Alert email (press Enter to skip email, configure later with .watchdog): "
      read -r WATCHDOG_EMAIL || WATCHDOG_EMAIL=""
      ;;
    *) echo "==> Watchdog alerts skipped. Enable later in Telegram: .watchdog on" ;;
  esac
fi
if [ -n "$WATCHDOG_EMAIL" ] || [ -n "$WATCHDOG_NTFY" ]; then
  mkdir -p assets/watchdog
  set +e
  WATCHDOG_EMAIL="$WATCHDOG_EMAIL" WATCHDOG_NTFY="$WATCHDOG_NTFY" node <<'NODE'
const fs = require("fs");
const email = (process.env.WATCHDOG_EMAIL || "").trim();
const ntfyTopic = (process.env.WATCHDOG_NTFY || "").trim();
if (email && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) { console.error("Invalid email, watchdog not configured: " + email); process.exit(3); }
fs.mkdirSync("assets/watchdog", { recursive: true });
fs.writeFileSync("assets/watchdog/watchdog_config.json",
  JSON.stringify({ enabled: true, email, ntfyTopic }, null, 2) + "\n", { mode: 0o600 });
// Auto side-effect plugins default OFF; the user opted in here, so
// explicitly enable the watchdog built-in as well.
fs.mkdirSync("assets/builtin", { recursive: true });
let bcfg = { disabled: [], enabled: [] };
try { bcfg = JSON.parse(fs.readFileSync("assets/builtin/config.json", "utf8")); } catch {}
bcfg.disabled = (bcfg.disabled || []).filter((x) => x !== "watchdog");
bcfg.enabled = [...new Set([...(bcfg.enabled || []), "watchdog"])].sort();
bcfg.autoDefaultsMigrated = true;
fs.writeFileSync("assets/builtin/config.json", JSON.stringify(bcfg, null, 2) + "\n");
console.log("==> Watchdog enabled" + (email ? ", alerts to " + email : "") + (ntfyTopic ? ", ntfy topic " + ntfyTopic : ""));
console.log("    First alert triggers a formsubmit.co activation email - click Activate once.");
NODE
  WD_RC=$?
  set -e
  if [ "$WD_RC" -eq 0 ]; then WATCHDOG_ENABLED=1; else WATCHDOG_EMAIL=""; WATCHDOG_NTFY=""; fi
fi

# --- systemd service (preferred supervisor) ---
SYSTEMD_INSTALLED=0
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
  if [ "$(id -u)" -eq 0 ]; then
    node scripts/generate-systemd-unit.cjs "$INSTALL_DIR" root > /etc/systemd/system/musegram.service
    systemctl daemon-reload
    systemctl enable musegram.service >/dev/null 2>&1 || true
    SYSTEMD_INSTALLED=1
    echo "==> systemd service installed: musegram.service (enabled at boot)"
    echo "    Start: systemctl start musegram   Logs: journalctl -u musegram -f"
  elif systemctl --user show-environment >/dev/null 2>&1; then
    mkdir -p "$HOME/.config/systemd/user"
    node scripts/generate-systemd-unit.cjs "$INSTALL_DIR" "$(id -un)" > "$HOME/.config/systemd/user/musegram.service"
    systemctl --user daemon-reload
    systemctl --user enable musegram.service >/dev/null 2>&1 || true
    SYSTEMD_INSTALLED=1
    echo "==> systemd user service installed: musegram.service (enabled at login)"
    echo "    Start: systemctl --user start musegram   Logs: journalctl --user -u musegram -f"
    echo "    For boot without login: loginctl enable-linger $(id -un)"
  fi
fi

echo "==> Done."
if [ "$SYSTEMD_INSTALLED" -eq 1 ]; then
  echo "    Musegram is managed by systemd (Restart=always, MemoryMax per memory budget)."
else
  echo "    No systemd on this system: start manually with: cd $INSTALL_DIR && pnpm start"
  echo "    (.restart exits the process; without a supervisor nothing restarts it."
  echo "     Alternatives: Docker with --restart=always, or pm2 start ecosystem.config.js)"
fi
echo "    Plugins: official feature plugins are in plugins-available/ (disabled by default)."
echo "             Install with .tpm i <name> in Telegram or the panel store; auto side-effect plugins install disabled, enable with .tpm enable <name>."

# --- manual steps the user must do (red, only for enabled features) ---
RED=$'\033[31m'; RESET=$'\033[0m'
TODO=()
if [ "$CONFIG_TEMPLATE" -eq 1 ]; then
  TODO+=("Fill in api_id/api_hash in config.json (get them at https://my.telegram.org), then start Musegram and log in with your phone number + code.")
elif [ "$SESSION_IMPORTED" -eq 0 ] && [ ! -s config.json ]; then
  TODO+=("No login session yet: start Musegram and log in, or re-run with --session-file <path>.")
fi
if [ "$WATCHDOG_ENABLED" -eq 1 ] && [ -n "$WATCHDOG_EMAIL" ]; then
  TODO+=("Watchdog email: open your mailbox ($WATCHDOG_EMAIL) and click the Activate link in the FormSubmit activation email. Check the spam folder too. Alert emails will NOT be delivered until you activate.")
fi
TODO+=("Plugins are NOT enabled by default: official feature plugins ship in plugins-available/. Install the ones you want with .tpm i <name> in Telegram (or the panel store, incl. Install all); auto side-effect plugins (listeners/cron/timers, e.g. auto-delete) install disabled and need .tpm enable <name>. Built-in system plugins are toggled in panel Settings. Third-party plugins are marked [third-party]; updating over one backs it up to backups/third-party/ and reports the path.")
TODO+=("Bot panel: after Musegram is logged in, send .panel in any chat. Musegram will automatically apply to @BotFather for a panel bot and reply with its link - open the bot and send /start to manage Musegram with buttons. No manual bot creation, public domain or port forwarding needed - the mini-app entry is auto-provisioned via a free Cloudflare quick tunnel and the menu button is bound automatically. Optional fixed domain entry: see README section on custom domain setup (DuckDNS + acme.sh + reverse proxy, then .panel url + .panel tunnel manual).")
if [ "$WATCHDOG_ENABLED" -eq 1 ] && [ -n "$WATCHDOG_NTFY" ]; then
  TODO+=("Watchdog ntfy: install the ntfy app and subscribe to topic: $WATCHDOG_NTFY")
fi
if [ "${#TODO[@]}" -gt 0 ]; then
  echo ""
  printf '%s============================================================%s\n' "$RED" "$RESET"
  printf '%s  ACTION REQUIRED - please do these manually:%s\n' "$RED" "$RESET"
  i=1
  for item in "${TODO[@]}"; do
    printf '%s  %d. %s%s\n' "$RED" "$i" "$item" "$RESET"
    i=$((i + 1))
  done
  printf '%s============================================================%s\n' "$RED" "$RESET"
fi
