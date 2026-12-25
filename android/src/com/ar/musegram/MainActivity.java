package com.ar.musegram;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ContentValues;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.provider.MediaStore;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.window.BackEvent;
import android.window.OnBackAnimationCallback;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import android.webkit.CookieManager;
import android.webkit.DownloadListener;
import android.webkit.JavascriptInterface;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.text.InputType;
import android.text.method.HideReturnsTransformationMethod;
import android.text.method.PasswordTransformationMethod;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

/**
 * Musegram App: paste the pairing token shown on the panel homepage,
 * exchange it for a 30-day session, then load the panel in a WebView.
 * Pairing token is AES-256-GCM wrapped (mg1.<iv>.<cipher+tag>) and
 * stored on-device encrypted with an Android Keystore key.
 */
public class MainActivity extends Activity {
    private static final int REQ_FILE = 1001;
    private final ExecutorService exec = Executors.newSingleThreadExecutor();
    private WebView web;
    private FrameLayout root;
    private EditText tokenInput;
    private TextView status;
    private Button connectBtn;
    private ValueCallback<Uri[]> fileCallback;
    private String panelHost = "";
    private PanelCache panelCache;
    private boolean cacheRevalidated = false;
    private boolean reloadedForUpdate = false;
    private View customView;
    private WebChromeClient.CustomViewCallback customViewCallback;
    private boolean backInFlight;
    private int insetTop, insetBottom, insetLeft, insetRight, imeBottom;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        root = new FrameLayout(this);
        setContentView(root);
        setupEdgeToEdge();
        boolean dark0 = dark();
        syncSystemBars(dark0, dark0 ? Color.BLACK : Color.parseColor("#F2F2F7"));
        registerBackCallback();
        String stored = loadStoredToken();
        if (stored != null && !stored.isEmpty() && tryOptimisticOpen(stored)) {
            // Cached session + cached shell: panel opens instantly,
            // cache/session refresh happens in the background.
            return;
        }
        if (stored != null && !stored.isEmpty()) {
            showLogin(stored);
            connect(stored);
        } else {
            showLogin("");
        }
    }

    private boolean dark() {
        return (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK)
                == Configuration.UI_MODE_NIGHT_YES;
    }

    private GradientDrawable round(int color, float radiusDp) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(radiusDp * getResources().getDisplayMetrics().density);
        return d;
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void syncSystemBars(boolean dark, int bg) {
        // Edge-to-edge (enforced at targetSdk 35+): bars transparent, the
        // page/login background shows through; only icon contrast flips.
        Window w = getWindow();
        // HyperOS 3 (Redmi K70E) first: solid white navigation bar in
        // light mode (black in dark), status bar matches page bg with
        // dark clock/battery icons via APPEARANCE_LIGHT_* below.
        // set*BarColor is ignored under enforced edge-to-edge on some
        // builds, so the panel .nav-bar also paints solid --nav-bg
        // through the gesture inset; both layers agree on white/black.
        w.setStatusBarColor(bg);
        w.setNavigationBarColor(dark ? Color.BLACK : Color.WHITE);
        if (Build.VERSION.SDK_INT >= 28) {
            w.setNavigationBarDividerColor(dark ? Color.BLACK : Color.WHITE);
        }
        root.setBackgroundColor(bg);
        // Icon contrast: light panel bg needs DARK clock/battery icons.
        // Deprecated SYSTEM_UI_FLAG_* is ignored on newer HyperOS /
        // targetSdk 36, leaving white icons washed out on the light
        // background — use WindowInsetsController appearance instead.
        if (Build.VERSION.SDK_INT >= 30) {
            android.view.WindowInsetsController c = w.getInsetsController();
            if (c != null) {
                int mask = android.view.WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | android.view.WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                c.setSystemBarsAppearance(dark ? 0 : mask, mask);
            }
        } else {
            int flags = w.getDecorView().getSystemUiVisibility();
            if (dark) flags &= ~(View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                    | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR);
            else flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                    | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            w.getDecorView().setSystemUiVisibility(flags);
        }
    }

    /**
     * Full-screen gesture layout: content draws behind status/nav bars.
     * Top inset (status bar / cutout) pads the root so the app bar never
     * sits under the punch-hole; bottom is left to the page CSS
     * (safe-area-inset-bottom inside the fixed tab bar) except when the
     * keyboard is up, where IME height pads the root so inputs and the
     * tab bar ride above the keyboard instead of being covered.
     * HTML5 fullscreen (customView) removes all padding.
     */
    private void setupEdgeToEdge() {
        Window w = getWindow();
        if (Build.VERSION.SDK_INT >= 30) w.setDecorFitsSystemWindows(false);
        if (Build.VERSION.SDK_INT >= 28) {
            WindowManager.LayoutParams lp = w.getAttributes();
            lp.layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            w.setAttributes(lp);
        }
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(
                        WindowInsets.Type.statusBars()
                                | WindowInsets.Type.displayCutout());
                android.graphics.Insets nav = insets.getInsets(
                        WindowInsets.Type.navigationBars());
                imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom;
                insetTop = bars.top;
                insetLeft = Math.max(bars.left, nav.left);
                insetRight = Math.max(bars.right, nav.right);
                insetBottom = nav.bottom;
            } else {
                insetTop = insets.getSystemWindowInsetTop();
                insetBottom = insets.getSystemWindowInsetBottom();
                insetLeft = insets.getSystemWindowInsetLeft();
                insetRight = insets.getSystemWindowInsetRight();
                imeBottom = 0;
            }
            applyRootPadding();
            return insets;
        });
    }

    private void applyRootPadding() {
        if (customView != null) {
            root.setPadding(0, 0, 0, 0);
        } else if (web != null) {
            // Panel: top/cutout only; tab bar handles bottom safe-area,
            // keyboard pads the whole WebView up.
            root.setPadding(insetLeft, insetTop, insetRight, imeBottom);
        } else {
            // Login: keep connect button clear of the gesture bar too.
            root.setPadding(insetLeft, insetTop, insetRight,
                    Math.max(insetBottom, imeBottom));
        }
    }

    @Override
    public void onConfigurationChanged(Configuration cfg) {
        super.onConfigurationChanged(cfg);
        // Rotation / dark-mode flip without activity restart (configChanges):
        // re-tint bars, WebView keeps scroll + page state.
        boolean dark = dark();
        syncSystemBars(dark, dark ? Color.BLACK : Color.parseColor("#F2F2F7"));
        root.requestApplyInsets();
    }

    private void pressFeedback(View v) {
        v.setOnTouchListener((view, e) -> {
            if (e.getAction() == MotionEvent.ACTION_DOWN) {
                view.animate().scaleX(0.97f).scaleY(0.97f).alpha(0.75f).setDuration(90).start();
            } else if (e.getAction() == MotionEvent.ACTION_UP
                    || e.getAction() == MotionEvent.ACTION_CANCEL) {
                view.animate().scaleX(1f).scaleY(1f).alpha(1f).setDuration(140).start();
            }
            return false;
        });
    }

    private void showLogin(String prefill) {
        root.removeAllViews();
        web = null;
        applyRootPadding();
        boolean dark = dark();
        int bg = dark ? Color.parseColor("#000000") : Color.parseColor("#F2F2F7");
        int card = dark ? Color.parseColor("#1C1C1E") : Color.WHITE;
        int text = dark ? Color.WHITE : Color.parseColor("#1C1C1E");
        int sub = dark ? Color.parseColor("#98989F") : Color.parseColor("#6C6C70");
        int field = dark ? Color.parseColor("#2C2C2E") : Color.parseColor("#F2F2F7");

        syncSystemBars(dark, bg);
        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(bg);
        LinearLayout col = new LinearLayout(this);
        col.setOrientation(LinearLayout.VERTICAL);
        col.setPadding(dp(24), dp(64), dp(24), dp(24));
        scroll.addView(col);

        TextView logo = new TextView(this);
        logo.setText("M");
        logo.setTextSize(40);
        logo.setTypeface(Typeface.DEFAULT_BOLD);
        logo.setTextColor(Color.WHITE);
        logo.setGravity(Gravity.CENTER);
        logo.setBackground(round(Color.parseColor("#007AFF"), 24));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(84), dp(84));
        lp.gravity = Gravity.CENTER_HORIZONTAL;
        col.addView(logo, lp);

        TextView title = new TextView(this);
        title.setText("Musegram");
        title.setTextSize(28);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setTextColor(text);
        title.setGravity(Gravity.CENTER);
        title.setPadding(0, dp(16), 0, dp(4));
        col.addView(title);

        TextView hint = new TextView(this);
        hint.setText("粘贴面板首页的 App 登录 Token");
        hint.setTextSize(14);
        hint.setTextColor(sub);
        hint.setGravity(Gravity.CENTER);
        hint.setPadding(0, 0, 0, dp(24));
        col.addView(hint);

        LinearLayout cardBox = new LinearLayout(this);
        cardBox.setOrientation(LinearLayout.VERTICAL);
        cardBox.setBackground(round(card, 24));
        cardBox.setElevation(dp(2));
        cardBox.setPadding(dp(16), dp(16), dp(16), dp(16));
        col.addView(cardBox);

        tokenInput = new EditText(this);
        tokenInput.setHint("mg1.…");
        tokenInput.setText(prefill);
        tokenInput.setTextSize(13);
        tokenInput.setTextColor(text);
        tokenInput.setHintTextColor(sub);
        tokenInput.setBackground(round(field, 14));
        tokenInput.setPadding(dp(14), dp(12), dp(14), dp(12));
        tokenInput.setMinLines(3);
        tokenInput.setGravity(Gravity.TOP);
        // Token masked by default; tap 查看 to reveal.
        tokenInput.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_VARIATION_PASSWORD
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
        tokenInput.setTransformationMethod(PasswordTransformationMethod.getInstance());
        cardBox.addView(tokenInput);

        Button toggleToken = new Button(this);
        toggleToken.setText("查看 Token");
        toggleToken.setAllCaps(false);
        toggleToken.setTextColor(Color.parseColor("#007AFF"));
        toggleToken.setBackground(round(dark ? Color.parseColor("#14304D") : Color.parseColor("#E5F1FF"), 999));
        LinearLayout.LayoutParams tp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(48));
        tp.topMargin = dp(10);
        final boolean[] tokenShown = {false};
        toggleToken.setOnClickListener(v -> {
            tokenShown[0] = !tokenShown[0];
            tokenInput.setTransformationMethod(tokenShown[0]
                    ? HideReturnsTransformationMethod.getInstance()
                    : PasswordTransformationMethod.getInstance());
            toggleToken.setText(tokenShown[0] ? "隐藏 Token" : "查看 Token");
        });
        pressFeedback(toggleToken);
        cardBox.addView(toggleToken, tp);

        Button paste = new Button(this);
        paste.setText("从剪贴板粘贴");
        paste.setAllCaps(false);
        paste.setTextColor(Color.parseColor("#007AFF"));
        paste.setBackground(round(dark ? Color.parseColor("#14304D") : Color.parseColor("#E5F1FF"), 999));
        LinearLayout.LayoutParams pp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(48));
        pp.topMargin = dp(10);
        paste.setOnClickListener(v -> {
            ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            ClipData cd = cm != null ? cm.getPrimaryClip() : null;
            if (cd != null && cd.getItemCount() > 0) {
                CharSequence t = cd.getItemAt(0).coerceToText(this);
                if (t != null) tokenInput.setText(t.toString().trim());
            } else {
                Toast.makeText(this, "剪贴板为空", Toast.LENGTH_SHORT).show();
            }
        });
        pressFeedback(paste);
        cardBox.addView(paste, pp);

        connectBtn = new Button(this);
        connectBtn.setText("连接");
        connectBtn.setAllCaps(false);
        connectBtn.setTextSize(16);
        connectBtn.setTypeface(Typeface.DEFAULT_BOLD);
        connectBtn.setTextColor(Color.WHITE);
        connectBtn.setBackground(round(Color.parseColor("#007AFF"), 999));
        LinearLayout.LayoutParams cp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(52));
        cp.topMargin = dp(10);
        connectBtn.setOnClickListener(v -> connect(tokenInput.getText().toString().trim()));
        pressFeedback(connectBtn);
        cardBox.addView(connectBtn, cp);

        status = new TextView(this);
        status.setTextSize(13);
        status.setTextColor(sub);
        status.setGravity(Gravity.CENTER);
        status.setPadding(0, dp(16), 0, 0);
        col.addView(status);

        root.addView(scroll);
    }

    private void setStatus(String s) {
        runOnUiThread(() -> {
            if (status != null) status.setText(s);
            if (connectBtn != null) { connectBtn.setEnabled(true); connectBtn.setText("连接"); connectBtn.setAlpha(1f); }
        });
    }

    /** Decrypt mg1 pairing token -> {u, s}. Returns null on failure. */
    static JSONObject decryptPairing(String token) throws Exception {
        String[] parts = token.trim().split("\\.");
        if (parts.length != 3 || !"mg1".equals(parts[0])) return null;
        byte[] iv = Base64.decode(parts[1], Base64.URL_SAFE);
        byte[] data = Base64.decode(parts[2], Base64.URL_SAFE);
        byte[] key = MessageDigest.getInstance("SHA-256")
                .digest("musegram-app-pairing-v1".getBytes(StandardCharsets.UTF_8));
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.DECRYPT_MODE, new SecretKeySpec(key, "AES"),
                new GCMParameterSpec(128, iv));
        byte[] plain = c.doFinal(data);
        return new JSONObject(new String(plain, StandardCharsets.UTF_8));
    }

    /** Session token payload carries exp (ms); 0 when unparseable. */
    private static long sessionExp(String session) {
        try {
            String payload = session.split("\\.")[0];
            byte[] raw = Base64.decode(payload,
                    Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING);
            return new JSONObject(new String(raw, StandardCharsets.UTF_8))
                    .optLong("exp", 0);
        } catch (Exception e) {
            return 0;
        }
    }

    /**
     * Optimistic open: with a stored pairing token and a still-valid
     * cached session, open the panel immediately (shell served from
     * local cache) instead of waiting for the exchange round-trip.
     * Background work refreshes the shell cache and, when the session
     * is within 7 days of expiry, silently exchanges a fresh one.
     */
    private boolean tryOptimisticOpen(String pairingToken) {
        try {
            JSONObject obj = decryptPairing(pairingToken);
            if (obj == null) return false;
            String base = obj.optString("u", "").replaceAll("/+$", "");
            String secret = obj.optString("s", "");
            if (!base.startsWith("https://") || secret.isEmpty()) return false;
            String session = loadSecret("session");
            long exp = session != null ? sessionExp(session) : 0;
            if (session == null || exp < System.currentTimeMillis() + 3600_000L) {
                return false;
            }
            openPanel(base, session);
            if (exp < System.currentTimeMillis() + 7L * 24 * 3600_000L) {
                exec.execute(() -> {
                    try {
                        String fresh = exchange(base, secret);
                        storeSecret("session", fresh);
                        runOnUiThread(() -> {
                            if (web != null) {
                                web.evaluateJavascript(
                                        "try{localStorage.setItem('panel_token',"
                                                + JSONObject.quote(fresh) + ")}catch(e){}",
                                        null);
                            }
                        });
                    } catch (Exception ignored) {
                        // Current session still valid; retry next launch.
                    }
                });
            }
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    /** Background shell revalidation: download only changed files. */
    private void revalidateCacheInBackground() {
        if (panelCache == null) return;
        cacheRevalidated = true;
        final PanelCache cache = panelCache;
        exec.execute(() -> {
            java.util.List<String> changed = cache.revalidate();
            if (changed.isEmpty() || !cache.servedFromCache || reloadedForUpdate) {
                return;
            }
            // Page on screen came from the old cache and files changed:
            // reload once so the update applies now, not next launch.
            reloadedForUpdate = true;
            runOnUiThread(() -> {
                if (web != null) {
                    Toast.makeText(this, "面板已更新", Toast.LENGTH_SHORT).show();
                    web.reload();
                    reloadedForUpdate = false; // next update may reload again
                }
            });
        });
    }

    private void connect(String pairingToken) {
        if (pairingToken == null || pairingToken.isEmpty()) {
            setStatus("请先粘贴 Token");
            return;
        }
        if (connectBtn != null) { connectBtn.setEnabled(false); connectBtn.setText("连接中…"); connectBtn.setAlpha(0.6f); }
        if (status != null) status.setText("正在连接…");
        exec.execute(() -> {
            try {
                JSONObject obj = decryptPairing(pairingToken);
                if (obj == null) {
                    setStatus("Token 格式不对，请从面板首页重新复制");
                    return;
                }
                String base = obj.optString("u", "").replaceAll("/+$", "");
                String secret = obj.optString("s", "");
                if (!base.startsWith("https://") || secret.isEmpty()) {
                    setStatus("Token 里没有有效的面板地址，请在面板首页重新生成");
                    return;
                }
                String session = exchange(base, secret);
                storeToken(pairingToken);
                storeSecret("session", session);
                runOnUiThread(() -> openPanel(base, session));
            } catch (Exception e) {
                setStatus("连接失败：" + e.getMessage());
            }
        });
    }

    private String exchange(String base, String secret) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(base + "/api/auth/app").openConnection();
        conn.setRequestMethod("POST");
        conn.setConnectTimeout(15000);
        conn.setReadTimeout(15000);
        conn.setDoOutput(true);
        conn.setRequestProperty("Content-Type", "application/json");
        JSONObject body = new JSONObject();
        body.put("token", secret);
        try (OutputStream os = conn.getOutputStream()) {
            os.write(body.toString().getBytes(StandardCharsets.UTF_8));
        }
        int code = conn.getResponseCode();
        InputStream is = code >= 200 && code < 300 ? conn.getInputStream() : conn.getErrorStream();
        StringBuilder sb = new StringBuilder();
        if (is != null) {
            try (BufferedReader br = new BufferedReader(new InputStreamReader(is, StandardCharsets.UTF_8))) {
                String line;
                while ((line = br.readLine()) != null) sb.append(line);
            }
        }
        JSONObject res = new JSONObject(sb.toString());
        if (code != 200) {
            throw new Exception(res.optString("error", "HTTP " + code));
        }
        String session = res.optString("token", "");
        if (session.isEmpty()) throw new Exception("服务器未返回会话");
        return session;
    }

    private void openPanel(String base, String session) {
        panelHost = Uri.parse(base).getHost();
        panelCache = new PanelCache(this, base);
        root.removeAllViews();
        web = new WebView(this);
        WebSettings ws = web.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setDatabaseEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setMediaPlaybackRequiresUserGesture(false);
        ws.setSupportMultipleWindows(false);
        ws.setAllowContentAccess(false);
        ws.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        ws.setGeolocationEnabled(false);
        ws.setSavePassword(false);
        ws.setSaveFormData(false);
        ws.setSafeBrowsingEnabled(true);
        ws.setCacheMode(WebSettings.LOAD_DEFAULT);
        ws.setLoadsImagesAutomatically(true);
        ws.setTextZoom(100);
        ws.setSupportZoom(false);
        ws.setBuiltInZoomControls(false);
        ws.setDisplayZoomControls(false);
        // Chromium already hardware-accelerates WebView content; forcing
        // LAYER_TYPE_HARDWARE adds a full-screen offscreen texture that is
        // repainted on every scroll/animation frame (visible jank).
        web.setOverScrollMode(View.OVER_SCROLL_NEVER);
        web.setVerticalScrollBarEnabled(false);
        web.setHorizontalScrollBarEnabled(false);
        ws.setOffscreenPreRaster(true);
        web.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false);
        CookieManager.getInstance().setAcceptCookie(true);
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, true);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public android.webkit.WebResourceResponse shouldInterceptRequest(
                    WebView view, WebResourceRequest req) {
                Uri u = req.getUrl();
                // Panel JS guards window.Telegram?.WebApp; in the app the
                // Telegram script is dead weight on the critical path.
                if ("telegram.org".equals(u.getHost())
                        && u.getPath() != null
                        && u.getPath().endsWith("telegram-web-app.js")) {
                    return new android.webkit.WebResourceResponse(
                            "application/javascript", "utf-8",
                            new java.io.ByteArrayInputStream(new byte[0]));
                }
                if ("GET".equals(req.getMethod()) && panelCache != null
                        && panelHost != null && panelHost.equals(u.getHost())) {
                    // Optimistic cache: shell files from disk instantly;
                    // background revalidation updates changed files only.
                    return panelCache.intercept(u.getPath());
                }
                return null;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                // Older panel servers may not ship the layered back
                // handler yet; inject a DOM-level fallback so the back
                // gesture still walks modal -> subpage -> tab -> home
                // instead of jumping straight to the exit dialog.
                view.evaluateJavascript(BACK_FALLBACK_JS, null);
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest req) {
                Uri u = req.getUrl();
                String scheme = u.getScheme();
                if ("https".equals(scheme) && panelHost != null && panelHost.equals(u.getHost())) {
                    return false;
                }
                try {
                    startActivity(new Intent(Intent.ACTION_VIEW, u));
                } catch (Exception ignored) {
                }
                return true;
            }
        });
        web.addJavascriptInterface(new NativeBridge(), "MusegramNative");
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onShowCustomView(View view, CustomViewCallback callback) {
                if (customView != null) {
                    callback.onCustomViewHidden();
                    return;
                }
                customView = view;
                customViewCallback = callback;
                view.setBackgroundColor(Color.BLACK);
                root.addView(view, new FrameLayout.LayoutParams(
                        FrameLayout.LayoutParams.MATCH_PARENT,
                        FrameLayout.LayoutParams.MATCH_PARENT));
                if (web != null) web.setVisibility(View.GONE);
                setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
                applyImmersive(true);
                applyRootPadding();
            }

            @Override
            public void onHideCustomView() {
                exitFullscreen();
            }

            @Override
            public boolean onShowFileChooser(WebView view, ValueCallback<Uri[]> callback,
                                             FileChooserParams params) {
                if (fileCallback != null) fileCallback.onReceiveValue(null);
                fileCallback = callback;
                Intent intent = params.createIntent();
                try {
                    startActivityForResult(intent, REQ_FILE);
                } catch (Exception e) {
                    fileCallback = null;
                    return false;
                }
                return true;
            }
        });
        web.setDownloadListener((url, userAgent, contentDisposition, mimeType, contentLength) -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
            } catch (Exception e) {
                Toast.makeText(this, "无法打开下载链接", Toast.LENGTH_SHORT).show();
            }
        });
        applyRootPadding();
        root.addView(web, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        web.loadUrl(base + "/#panel_token=" + Uri.encode(session));
        revalidateCacheInBackground();
    }

    /** Native bridge exposed to the panel page as window.MusegramNative. */
    private class NativeBridge {
        /** Panel shows this as 客户端版本 next to the server 面板版本. */
        @JavascriptInterface
        public String getVersion() {
            try {
                return getPackageManager().getPackageInfo(getPackageName(), 0).versionName;
            } catch (Exception e) {
                return "";
            }
        }

        /** Panel detected a new shell via manifest poll: pull it now. */
        @JavascriptInterface
        public void forceShellUpdate() {
            runOnUiThread(() -> revalidateCacheInBackground());
        }

        /** Share a text file (e.g. redacted logs) via the system sheet. */
        @JavascriptInterface
        public void shareTextFile(String name, String content) {
            runOnUiThread(() -> {
                try {
                    String text = content == null ? "" : content;
                    if (text.length() > 200000) text = text.substring(0, 200000) + "\n[已截断，完整内容请用下载]";
                    Intent i = new Intent(Intent.ACTION_SEND);
                    i.setType("text/plain");
                    i.putExtra(Intent.EXTRA_SUBJECT, name == null ? "musegram.log" : name);
                    i.putExtra(Intent.EXTRA_TEXT, text);
                    startActivity(Intent.createChooser(i, "分享"));
                } catch (Exception e) {
                    Toast.makeText(MainActivity.this, "分享失败", Toast.LENGTH_SHORT).show();
                }
            });
        }

        /** Save a text file (e.g. redacted logs) to the Downloads folder. */
        @JavascriptInterface
        public void downloadTextFile(String name, String content) {
            new Thread(() -> {
                boolean ok = false;
                try {
                    String fileName = (name == null || name.isEmpty()) ? "musegram.log" : name;
                    byte[] bytes = (content == null ? "" : content).getBytes(StandardCharsets.UTF_8);
                    if (Build.VERSION.SDK_INT >= 29) {
                        ContentValues cv = new ContentValues();
                        cv.put(MediaStore.Downloads.DISPLAY_NAME, fileName);
                        cv.put(MediaStore.Downloads.MIME_TYPE, "text/plain");
                        cv.put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
                        Uri uri = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, cv);
                        if (uri != null) {
                            try (java.io.OutputStream os = getContentResolver().openOutputStream(uri)) {
                                if (os != null) { os.write(bytes); ok = true; }
                            }
                        }
                    } else {
                        java.io.File dir = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
                        if (dir != null) {
                            java.nio.file.Files.write(new java.io.File(dir, fileName).toPath(), bytes);
                            ok = true;
                        }
                    }
                } catch (Exception ignored) { }
                final boolean done = ok;
                runOnUiThread(() -> Toast.makeText(MainActivity.this,
                        done ? "已保存到下载目录" : "保存失败，请用分享", Toast.LENGTH_SHORT).show());
            }).start();
        }

        @JavascriptInterface
        public void playVideo(String url, String title) {
            if (url == null || !url.startsWith("https://")) return;
            runOnUiThread(() -> {
                Intent i = new Intent(MainActivity.this, VideoActivity.class);
                i.putExtra("url", url);
                i.putExtra("title", title == null ? "" : title);
                startActivity(i);
            });
        }
    }

    private void applyImmersive(boolean on) {
        android.view.WindowInsetsController c = getWindow().getInsetsController();
        if (c == null) return;
        if (on) {
            c.hide(android.view.WindowInsets.Type.statusBars()
                    | android.view.WindowInsets.Type.navigationBars());
            c.setSystemBarsBehavior(
                    android.view.WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
        } else {
            c.show(android.view.WindowInsets.Type.statusBars()
                    | android.view.WindowInsets.Type.navigationBars());
        }
    }

    private void exitFullscreen() {
        if (customView == null) return;
        root.removeView(customView);
        customView = null;
        if (customViewCallback != null) {
            customViewCallback.onCustomViewHidden();
            customViewCallback = null;
        }
        if (web != null) web.setVisibility(View.VISIBLE);
        setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
        applyImmersive(false);
        boolean dark = dark();
        syncSystemBars(dark, dark ? Color.BLACK : Color.parseColor("#F2F2F7"));
        applyRootPadding();
        root.requestApplyInsets();
    }

    @Override protected void onPause() { if (web != null) web.onPause(); super.onPause(); }
    @Override protected void onResume() {
        super.onResume();
        boolean dark = dark();
        syncSystemBars(dark, dark ? Color.BLACK : Color.parseColor("#F2F2F7"));
        if (web != null) web.onResume();
        revalidateCacheInBackground(); // pick up panel updates without force-stop
    }
    @Override public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        // Keep HTTP cache (fonts) and the optimistic shell cache intact;
        // both are what make the next launch instant.
    }
    @Override protected void onDestroy() {
        if (web != null) { web.stopLoading(); web.destroy(); web = null; }
        exec.shutdownNow();
        super.onDestroy();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_FILE && fileCallback != null) {
            Uri[] result = null;
            if (resultCode == RESULT_OK && data != null) {
                if (data.getClipData() != null) {
                    int n = data.getClipData().getItemCount();
                    result = new Uri[n];
                    for (int i = 0; i < n; i++) result[i] = data.getClipData().getItemAt(i).getUri();
                } else if (data.getData() != null) {
                    result = new Uri[]{data.getData()};
                }
            }
            fileCallback.onReceiveValue(result);
            fileCallback = null;
        }
    }

    /**
     * Layered back: the gesture means "one level up", not "exit".
     * Order: HTML5 fullscreen -> page layers (modal/sheet, OpenList
     * directory, settings subpage, non-home tab; see __mgHandleBack in
     * app.js) -> only at the home root the disconnect/exit dialog.
     */
    private void handleBack() {
        if (customView != null) {
            exitFullscreen();
            return;
        }
        if (web == null) {
            finish();
            return;
        }
        if (backInFlight) return;
        backInFlight = true;
        web.evaluateJavascript(
                "window.__mgHandleBack ? String(window.__mgHandleBack()) : 'false'",
                value -> {
                    backInFlight = false;
                    resetBackTransform(true);
                    if (!"\"true\"".equals(value)) showRootBackDialog();
                });
    }

    private void showRootBackDialog() {
        if (web == null) { finish(); return; }
        new AlertDialog.Builder(this)
                .setTitle("Musegram")
                .setMessage("断开连接并清除本机保存的 Token？")
                .setPositiveButton("断开", (d, w) -> {
                    clearStoredToken();
                    if (panelCache != null) panelCache.clear();
                    if (web != null) {
                        web.clearCache(true);
                        web.destroy();
                        web = null;
                    }
                    showLogin("");
                })
                .setNegativeButton("退出 App", (d, w) -> finish())
                .setNeutralButton("取消", null)
                .show();
    }

    @Override
    public void onBackPressed() {
        // Pre-API-33 path (and predictive-back disabled devices).
        handleBack();
    }

    /**
     * Predictive back (API 33+, progress on 34+): the page follows the
     * edge swipe (translate + slight scale, direction by swipe edge),
     * cancelling springs it back, committing runs the layered handler.
     * Registering a callback also stops the system from finishing the
     * activity at the root, so root shows the dialog instead of exiting.
     */
    private void registerBackCallback() {
        if (Build.VERSION.SDK_INT >= 34) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    new OnBackAnimationCallback() {
                        @Override public void onBackStarted(BackEvent e) {
                            applyBackProgress(e);
                        }
                        @Override public void onBackProgressed(BackEvent e) {
                            applyBackProgress(e);
                        }
                        @Override public void onBackCancelled() {
                            resetBackTransform(true);
                        }
                        @Override public void onBackInvoked() {
                            handleBack();
                        }
                    });
        } else if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    (OnBackInvokedCallback) this::handleBack);
        }
    }

    private void applyBackProgress(BackEvent e) {
        View target = customView != null ? customView : web;
        if (target == null) return;
        float p = Math.min(1f, Math.max(0f, e.getProgress()));
        float dir = e.getSwipeEdge() == BackEvent.EDGE_LEFT ? 1f : -1f;
        target.setTranslationX(dir * p * dp(56));
        float s = 1f - 0.045f * p;
        target.setScaleX(s);
        target.setScaleY(s);
    }

    private void resetBackTransform(boolean animate) {
        View target = customView != null ? customView : web;
        if (target == null) return;
        if (animate) {
            target.animate().translationX(0f).scaleX(1f).scaleY(1f)
                    .setDuration(180).start();
        } else {
            target.setTranslationX(0f);
            target.setScaleX(1f);
            target.setScaleY(1f);
        }
    }

    /** DOM-level layered-back fallback for older panel builds. */
    private static final String BACK_FALLBACK_JS =
            "(function(){if(window.__mgHandleBack)return;"
            + "window.__mgHandleBack=function(){"
            + "if(document.fullscreenElement){document.exitFullscreen();return true;}"
            + "var m=document.querySelector('#modal');"
            + "if(m&&!m.classList.contains('hidden')){"
            + "var c=[...m.querySelectorAll('button')].find(b=>/^(关闭|取消)$/.test(b.textContent.trim()));"
            + "if(c)c.click();else m.classList.add('hidden');return true;}"
            + "var vis=[...document.querySelectorAll('.page')].find(p=>!p.classList.contains('hidden'));"
            + "var name=vis?vis.dataset.page:'';"
            + "if(name==='settings-detail'||name==='settings-admin'){"
            + "var b=document.querySelector('[data-go=\"settings\"].back-btn')||document.querySelector('.nav-item[data-go=\"settings\"]');"
            + "if(b){b.click();return true;}}"
            + "if(name&&name!=='home'){var h=document.querySelector('.nav-item[data-go=\"home\"]');"
            + "if(h){h.click();return true;}}"
            + "return false;};})()";

    /* ===== Token at rest: Android Keystore AES-GCM ===== */
    private SecretKey keystoreKey() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        if (ks.containsAlias("musegram_token")) {
            return ((KeyStore.SecretKeyEntry) ks.getEntry("musegram_token", null)).getSecretKey();
        }
        KeyGenerator gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        gen.init(new KeyGenParameterSpec.Builder("musegram_token",
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        return gen.generateKey();
    }

    private void storeToken(String token) {
        storeSecret("token", token);
    }

    private String loadStoredToken() {
        return loadSecret("token");
    }

    /** Keystore-encrypted secret; "token" keeps its legacy pref keys. */
    private void storeSecret(String name, String value) {
        try {
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, keystoreKey());
            byte[] enc = c.doFinal(value.getBytes(StandardCharsets.UTF_8));
            String ivKey = "token".equals(name) ? "iv" : name + "_iv";
            getSharedPreferences("musegram", MODE_PRIVATE).edit()
                    .putString(ivKey, Base64.encodeToString(c.getIV(), Base64.NO_WRAP))
                    .putString(name, Base64.encodeToString(enc, Base64.NO_WRAP))
                    .apply();
        } catch (Exception ignored) {
        }
    }

    private String loadSecret(String name) {
        try {
            SharedPreferences sp = getSharedPreferences("musegram", MODE_PRIVATE);
            String ivKey = "token".equals(name) ? "iv" : name + "_iv";
            String iv = sp.getString(ivKey, null);
            String enc = sp.getString(name, null);
            if (iv == null || enc == null) return null;
            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.DECRYPT_MODE, keystoreKey(),
                    new GCMParameterSpec(128, Base64.decode(iv, Base64.NO_WRAP)));
            return new String(c.doFinal(Base64.decode(enc, Base64.NO_WRAP)), StandardCharsets.UTF_8);
        } catch (Exception e) {
            return null;
        }
    }

    private void clearStoredToken() {
        getSharedPreferences("musegram", MODE_PRIVATE).edit().clear().apply();
    }
}
