package com.ar.musegram;

import android.content.Context;
import android.webkit.WebResourceResponse;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * Optimistic local cache for the panel shell (index.html / app.js /
 * styles.css / logo). The WebView is served these files from disk
 * instantly on launch; in the background the app fetches
 * /app-manifest.json (If-None-Match, 304 when unchanged) and downloads
 * only files whose sha256 differs, verifying each download before an
 * atomic replace. Unchanged files keep being served from cache.
 */
final class PanelCache {
    private static final String[] SHELL_PATHS = {
            "/", "/index.html", "/app.js", "/styles.css",
            "/logo-circle.png", "/logo.png",
    };

    private final File dir;
    private final String base;
    volatile boolean servedFromCache = false;

    PanelCache(Context ctx, String base) {
        this.base = base;
        String key = sha256Hex(base.getBytes(StandardCharsets.UTF_8)).substring(0, 16);
        this.dir = new File(new File(ctx.getFilesDir(), "panel-cache"), key);
        //noinspection ResultOfMethodCallIgnored
        dir.mkdirs();
    }

    private File fileFor(String path) {
        String name = "/".equals(path) ? "index.html" : path.substring(1);
        if (name.contains("/") || name.contains("..")) return null;
        return new File(dir, name);
    }

    private static String mimeFor(String path) {
        if (path.endsWith(".js")) return "application/javascript";
        if (path.endsWith(".css")) return "text/css";
        if (path.endsWith(".png")) return "image/png";
        return "text/html";
    }

    /** Serve a shell file from cache, or null to fall through to network. */
    WebResourceResponse intercept(String path) {
        boolean shell = false;
        for (String p : SHELL_PATHS) if (p.equals(path)) { shell = true; break; }
        if (!shell) return null;
        File f = fileFor(path);
        if (f == null || !f.isFile() || f.length() == 0) return null;
        try {
            byte[] data = readAll(new FileInputStream(f));
            servedFromCache = true;
            Map<String, String> headers = new HashMap<>();
            headers.put("Cache-Control", "no-cache");
            String mime = mimeFor(path);
            String enc = mime.startsWith("image/") ? null : "utf-8";
            return new WebResourceResponse(mime, enc, 200, "OK", headers,
                    new ByteArrayInputStream(data));
        } catch (Exception e) {
            return null;
        }
    }

    boolean hasShell() {
        File idx = fileFor("/index.html");
        File js = fileFor("/app.js");
        return idx != null && idx.isFile() && js != null && js.isFile();
    }

    /**
     * Background revalidation. Returns paths that changed on disk
     * (empty when manifest is 304 or everything already matches).
     * Network/parse failures return empty and keep the old cache.
     */
    List<String> revalidate() {
        List<String> changed = new ArrayList<>();
        try {
            JSONObject local = readManifest();
            String localEtag = local != null ? local.optString("etag", "") : "";
            Map<String, String> localSha = new HashMap<>();
            if (local != null) {
                JSONArray lf = local.optJSONArray("files");
                if (lf != null) {
                    for (int i = 0; i < lf.length(); i++) {
                        JSONObject o = lf.optJSONObject(i);
                        if (o != null) localSha.put(o.optString("path"), o.optString("sha256"));
                    }
                }
            }

            HttpURLConnection conn = open(base + "/app-manifest.json");
            if (!localEtag.isEmpty()) conn.setRequestProperty("If-None-Match", localEtag);
            int code = conn.getResponseCode();
            if (code == 304) return changed; // nothing changed: keep cache
            if (code != 200) return changed;
            String etag = conn.getHeaderField("ETag");
            JSONObject remote = new JSONObject(new String(
                    readAll(conn.getInputStream()), StandardCharsets.UTF_8));
            JSONArray files = remote.optJSONArray("files");
            if (files == null) return changed;

            for (int i = 0; i < files.length(); i++) {
                JSONObject o = files.optJSONObject(i);
                if (o == null) continue;
                String path = o.optString("path");
                String sha = o.optString("sha256");
                File target = fileFor(path);
                if (target == null || sha.isEmpty()) continue;
                if (sha.equals(localSha.get(path)) && target.isFile()) continue;
                // Changed or missing: download only this file.
                if (download(path, sha, target)) changed.add(path);
            }
            // Persist manifest only when every listed file is present,
            // so a partial failure retries the missing files next launch.
            boolean complete = true;
            for (int i = 0; i < files.length(); i++) {
                JSONObject o = files.optJSONObject(i);
                if (o == null) continue;
                File t = fileFor(o.optString("path"));
                if (t == null || !t.isFile()) { complete = false; break; }
            }
            if (complete) {
                remote.put("etag", etag == null ? "" : etag);
                writeAtomic(new File(dir, "manifest.json"),
                        remote.toString().getBytes(StandardCharsets.UTF_8));
            }
        } catch (Exception ignored) {
            // Offline / server down: cached shell keeps working.
        }
        return changed;
    }

    private boolean download(String path, String expectSha, File target) {
        try {
            HttpURLConnection conn = open(base + path);
            if (conn.getResponseCode() != 200) return false;
            byte[] data = readAll(conn.getInputStream());
            if (!sha256Hex(data).equals(expectSha)) return false;
            writeAtomic(target, data);
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    private HttpURLConnection open(String url) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(url).openConnection();
        conn.setConnectTimeout(10000);
        conn.setReadTimeout(20000);
        conn.setRequestProperty("User-Agent", "MusegramApp");
        return conn;
    }

    private JSONObject readManifest() {
        try {
            File f = new File(dir, "manifest.json");
            if (!f.isFile()) return null;
            return new JSONObject(new String(
                    readAll(new FileInputStream(f)), StandardCharsets.UTF_8));
        } catch (Exception e) {
            return null;
        }
    }

    void clear() {
        File[] files = dir.listFiles();
        if (files != null) {
            for (File f : files) {
                //noinspection ResultOfMethodCallIgnored
                f.delete();
            }
        }
        servedFromCache = false;
    }

    private static void writeAtomic(File target, byte[] data) throws Exception {
        File tmp = new File(target.getParentFile(), target.getName() + ".tmp");
        try (FileOutputStream os = new FileOutputStream(tmp)) {
            os.write(data);
        }
        if (!tmp.renameTo(target)) {
            //noinspection ResultOfMethodCallIgnored
            target.delete();
            if (!tmp.renameTo(target)) throw new Exception("rename failed: " + target);
        }
    }

    static byte[] readAll(InputStream is) throws Exception {
        try (InputStream in = is) {
            java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
            byte[] buf = new byte[16384];
            int n;
            while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
            return out.toByteArray();
        }
    }

    static String sha256Hex(byte[] data) {
        try {
            byte[] digest = MessageDigest.getInstance("SHA-256").digest(data);
            StringBuilder sb = new StringBuilder();
            for (byte b : digest) sb.append(String.format("%02x", b));
            return sb.toString();
        } catch (Exception e) {
            return "";
        }
    }
}
