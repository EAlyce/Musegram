package com.ar.musegram;

import android.app.Activity;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.media.AudioManager;
import android.media.MediaPlayer;
import android.net.Uri;
import android.os.Bundle;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.webkit.CookieManager;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.MediaController;
import android.widget.ProgressBar;
import android.widget.TextView;
import android.widget.Toast;
import android.widget.VideoView;

import com.arthenica.ffmpegkit.FFmpegKit;
import com.arthenica.ffmpegkit.FFmpegSession;
import com.arthenica.ffmpegkit.FFprobeKit;
import com.arthenica.ffmpegkit.ReturnCode;

import java.io.File;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Native fullscreen video player (landscape, immersive).
 * First tries direct streaming via VideoView/MediaPlayer with the panel
 * cookies; formats MediaPlayer cannot decode (mkv/avi/hevc/...) fall back
 * to an FFmpegKit transcode (libx264 + aac) into a cache mp4, then play.
 */
public class VideoActivity extends Activity {
    private static final long CACHE_MAX_BYTES = 500L * 1024 * 1024;
    private static final long CACHE_MAX_AGE_MS = 24L * 60 * 60 * 1000;

    private VideoView video;
    private FrameLayout overlay;
    private TextView overlayText;
    private ProgressBar overlayBar;
    private String url = "";
    private String title = "";
    private boolean transcoded;
    private boolean transcodeRunning;
    private long transcodeSessionId = -1;
    private int savedPosition;
    private boolean wasPlaying;
    private MediaController controller;
    private MediaPlayer player;
    private TextView gestureHint;
    private AudioManager audio;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        url = getIntent().getStringExtra("url");
        title = getIntent().getStringExtra("title");
        if (url == null) url = "";
        if (title == null) title = "";
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        immersive();

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        video = new VideoView(this);
        FrameLayout.LayoutParams vlp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT);
        vlp.gravity = Gravity.CENTER;
        root.addView(video, vlp);

        controller = new MediaController(this);
        controller.setAnchorView(video);
        video.setMediaController(controller);
        video.setOnPreparedListener(mp -> {
            player = mp;
            hideOverlay();
            if (savedPosition > 0) video.seekTo(savedPosition);
            video.start();
            controller.show(3000);
        });
        video.setOnErrorListener((mp, what, extra) -> {
            if (!transcoded && !transcodeRunning) {
                startTranscode();
            } else {
                hideOverlay();
                Toast.makeText(this, "播放失败（" + what + "/" + extra + "）", Toast.LENGTH_LONG).show();
                finish();
            }
            return true;
        });
        video.setOnCompletionListener(mp -> finish());

        // Close button (top-right, iOS-style translucent pill)
        Button close = new Button(this);
        close.setText("✕");
        close.setAllCaps(false);
        close.setTextColor(Color.WHITE);
        close.setTextSize(15);
        GradientDrawable pill = new GradientDrawable();
        pill.setColor(Color.argb(90, 60, 60, 67));
        pill.setCornerRadius(dp(999));
        close.setBackground(pill);
        FrameLayout.LayoutParams clp = new FrameLayout.LayoutParams(dp(40), dp(40));
        clp.gravity = Gravity.TOP | Gravity.END;
        clp.setMargins(0, dp(14), dp(14), 0);
        close.setOnClickListener(v -> finish());
        root.addView(close, clp);

        if (!title.isEmpty()) {
            TextView t = new TextView(this);
            t.setText(title);
            t.setTextColor(Color.WHITE);
            t.setTextSize(13);
            t.setSingleLine(true);
            t.setShadowLayer(4, 0, 1, Color.BLACK);
            FrameLayout.LayoutParams tlp = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT);
            tlp.gravity = Gravity.TOP | Gravity.START;
            tlp.setMargins(dp(16), dp(20), dp(64), 0);
            root.addView(t, tlp);
        }

        // Transcode / loading overlay
        overlay = new FrameLayout(this);
        overlay.setBackgroundColor(Color.argb(160, 0, 0, 0));
        LinearLayout col = new LinearLayout(this);
        col.setOrientation(LinearLayout.VERTICAL);
        col.setGravity(Gravity.CENTER);
        overlayBar = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        overlayBar.setIndeterminate(true);
        LinearLayout.LayoutParams blp = new LinearLayout.LayoutParams(dp(260), dp(6));
        col.addView(overlayBar, blp);
        overlayText = new TextView(this);
        overlayText.setTextColor(Color.WHITE);
        overlayText.setTextSize(14);
        overlayText.setGravity(Gravity.CENTER);
        overlayText.setPadding(0, dp(14), 0, dp(14));
        col.addView(overlayText);
        Button cancel = new Button(this);
        cancel.setText("取消");
        cancel.setAllCaps(false);
        cancel.setTextColor(Color.WHITE);
        GradientDrawable cp = new GradientDrawable();
        cp.setColor(Color.argb(90, 60, 60, 67));
        cp.setCornerRadius(dp(999));
        cancel.setBackground(cp);
        cancel.setOnClickListener(v -> finish());
        LinearLayout.LayoutParams canLp = new LinearLayout.LayoutParams(dp(120), dp(42));
        canLp.gravity = Gravity.CENTER_HORIZONTAL;
        col.addView(cancel, canLp);
        FrameLayout.LayoutParams colLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT);
        colLp.gravity = Gravity.CENTER;
        overlay.addView(col, colLp);
        overlay.setVisibility(View.GONE);
        root.addView(overlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Gesture hint pill (seek / volume / brightness / speed)
        gestureHint = new TextView(this);
        gestureHint.setTextColor(Color.WHITE);
        gestureHint.setTextSize(15);
        gestureHint.setGravity(Gravity.CENTER);
        GradientDrawable hintBg = new GradientDrawable();
        hintBg.setColor(Color.argb(140, 28, 28, 30));
        hintBg.setCornerRadius(dp(999));
        gestureHint.setBackground(hintBg);
        gestureHint.setPadding(dp(18), dp(10), dp(18), dp(10));
        gestureHint.setVisibility(View.GONE);
        FrameLayout.LayoutParams hlp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT);
        hlp.gravity = Gravity.CENTER;
        root.addView(gestureHint, hlp);
        audio = (AudioManager) getSystemService(AUDIO_SERVICE);
        installGestures(root);

        // Cutout / gesture-bar insets: keep close button + title clear
        // of the punch-hole in landscape; video itself stays full-bleed.
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(
                        WindowInsets.Type.statusBars()
                                | WindowInsets.Type.navigationBars()
                                | WindowInsets.Type.displayCutout());
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            }
            return insets;
        });

        setContentView(root);
        playDirect();
    }


    private void showHint(String s) {
        gestureHint.setText(s);
        gestureHint.setVisibility(View.VISIBLE);
    }

    private void hideHintDelayed() {
        gestureHint.postDelayed(() -> gestureHint.setVisibility(View.GONE), 450);
    }

    /**
     * Full-screen video gestures. Touches starting within 28dp of any
     * edge are left to the system (back / home gesture) so edge-swipe
     * back never fights seek/volume. Elsewhere:
     * single tap = play/pause + controls, double tap left/right = -/+10s,
     * horizontal drag = seek preview (commit on release),
     * vertical drag left half = brightness, right half = volume,
     * long press = 2x while held.
     */
    private void installGestures(FrameLayout root) {
        final float edge = dp(28);
        final float[] down = new float[4]; // x, y, time, lastTapTime
        final int[] mode = {0}; // 0 none 1 seek 2 bright 3 volume 4 speed
        final float[] startVal = new float[3]; // pos ms, brightness, volume
        final boolean[] moved = new boolean[1];
        root.setOnTouchListener((v, e) -> {
            int w = v.getWidth(), h = v.getHeight();
            switch (e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN: {
                    down[0] = e.getX(); down[1] = e.getY();
                    down[2] = e.getEventTime();
                    moved[0] = false; mode[0] = 0;
                    if (e.getX() < edge || e.getX() > w - edge
                            || e.getY() < edge || e.getY() > h - edge) {
                        mode[0] = -1; // system gesture zone
                    }
                    startVal[0] = video.getCurrentPosition();
                    float b = getWindow().getAttributes().screenBrightness;
                    startVal[1] = b < 0 ? 0.5f : b;
                    startVal[2] = audio != null
                            ? audio.getStreamVolume(AudioManager.STREAM_MUSIC) : 0;
                    return true;
                }
                case MotionEvent.ACTION_MOVE: {
                    if (mode[0] == -1) return true;
                    float dx = e.getX() - down[0], dy = e.getY() - down[1];
                    if (!moved[0] && Math.hypot(dx, dy) > dp(14)) {
                        moved[0] = true;
                        mode[0] = Math.abs(dx) > Math.abs(dy) ? 1
                                : (down[0] < w / 2f ? 2 : 3);
                    }
                    if (!moved[0]) {
                        if (mode[0] == 0 && e.getEventTime() - down[2] > 450
                                && player != null) {
                            mode[0] = 4;
                            try {
                                player.setPlaybackParams(
                                        player.getPlaybackParams().setSpeed(2f));
                                showHint("2.0x");
                            } catch (Exception ignored) { }
                        }
                        return true;
                    }
                    if (mode[0] == 1) {
                        int dur = Math.max(1, video.getDuration());
                        int target = (int) Math.max(0, Math.min(dur,
                                startVal[0] + dx / Math.max(1, w) * dur));
                        showHint(fmtTime(target / 1000.0) + " / "
                                + fmtTime(dur / 1000.0));
                        down[3] = target; // reuse slot as pending seek
                    } else if (mode[0] == 2) {
                        float nb = Math.max(0.02f, Math.min(1f,
                                startVal[1] - dy / Math.max(1, h)));
                        WindowManager.LayoutParams lp = getWindow().getAttributes();
                        lp.screenBrightness = nb;
                        getWindow().setAttributes(lp);
                        showHint("亮度 " + Math.round(nb * 100) + "%");
                    } else if (mode[0] == 3 && audio != null) {
                        int max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                        int nv = (int) Math.max(0, Math.min(max,
                                startVal[2] - dy / Math.max(1, h) * max));
                        audio.setStreamVolume(AudioManager.STREAM_MUSIC, nv, 0);
                        showHint("音量 " + Math.round(nv * 100f / Math.max(1, max)) + "%");
                    }
                    return true;
                }
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL: {
                    if (mode[0] == 1 && moved[0]) video.seekTo((int) down[3]);
                    if (mode[0] == 4 && player != null) {
                        try {
                            player.setPlaybackParams(
                                    player.getPlaybackParams().setSpeed(1f));
                        } catch (Exception ignored) { }
                    }
                    if (mode[0] == 0 && !moved[0]
                            && e.getActionMasked() == MotionEvent.ACTION_UP) {
                        long now = e.getEventTime();
                        // down[3] holds last tap time outside seek mode
                        if (now - (long) down[3] < 300) {
                            int delta = e.getX() < w / 2f ? -10000 : 10000;
                            video.seekTo(Math.max(0,
                                    video.getCurrentPosition() + delta));
                            showHint(delta < 0 ? "-10s" : "+10s");
                            down[3] = 0;
                        } else {
                            down[3] = now;
                            if (video.isPlaying()) video.pause();
                            else video.start();
                            controller.show(3000);
                        }
                    }
                    hideHintDelayed();
                    mode[0] = 0;
                    return true;
                }
                default:
                    return true;
            }
        });
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void immersive() {
        WindowInsetsController c = getWindow().getInsetsController();
        if (c != null) {
            c.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
            c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) immersive();
    }

    private Map<String, String> headers() {
        Map<String, String> h = new HashMap<>();
        String cookie = CookieManager.getInstance().getCookie(url);
        if (cookie != null && !cookie.isEmpty()) h.put("Cookie", cookie);
        return h;
    }

    private void playDirect() {
        showOverlay("正在加载…", -1);
        video.setVideoURI(Uri.parse(url), headers());
        video.requestFocus();
    }

    private void showOverlay(String text, int percent) {
        runOnUiThread(() -> {
            overlay.setVisibility(View.VISIBLE);
            overlayText.setText(text);
            if (percent >= 0) {
                overlayBar.setIndeterminate(false);
                overlayBar.setMax(100);
                overlayBar.setProgress(percent);
            } else {
                overlayBar.setIndeterminate(true);
            }
        });
    }

    private void hideOverlay() {
        runOnUiThread(() -> overlay.setVisibility(View.GONE));
    }

    private File transcodeDir() {
        File dir = new File(getCacheDir(), "video-transcode");
        if (!dir.exists()) dir.mkdirs();
        return dir;
    }

    /** Keep the transcode cache bounded: drop >24h files, then oldest over cap. */
    private void pruneCache(File keep) {
        File[] files = transcodeDir().listFiles();
        if (files == null) return;
        long now = System.currentTimeMillis();
        List<File> rest = new ArrayList<>();
        for (File f : files) {
            if (keep != null && f.equals(keep)) continue;
            if (now - f.lastModified() > CACHE_MAX_AGE_MS) {
                f.delete();
            } else {
                rest.add(f);
            }
        }
        rest.sort(Comparator.comparingLong(File::lastModified));
        long total = 0;
        for (File f : rest) total += f.length();
        for (File f : rest) {
            if (total <= CACHE_MAX_BYTES) break;
            total -= f.length();
            f.delete();
        }
    }

    private double probeDurationSeconds(String cookie) {
        try {
            List<String> args = new ArrayList<>(Arrays.asList(
                    "-v", "error"));
            if (cookie != null && !cookie.isEmpty()) {
                args.add("-headers");
                args.add("Cookie: " + cookie + "\r\n");
            }
            args.addAll(Arrays.asList("-show_entries", "format=duration",
                    "-of", "csv=p=0", url));
            String out = FFprobeKit.executeWithArguments(
                    args.toArray(new String[0])).getOutput();
            if (out != null) return Double.parseDouble(out.trim());
        } catch (Exception ignored) {
        }
        return 0;
    }

    private void startTranscode() {
        transcodeRunning = true;
        showOverlay("此格式需转码，正在准备…", -1);
        new Thread(() -> {
            String cookie = CookieManager.getInstance().getCookie(url);
            double duration = probeDurationSeconds(cookie);
            File out = new File(transcodeDir(),
                    "transcode-" + System.currentTimeMillis() + ".mp4");
            pruneCache(out);
            List<String> args = new ArrayList<>();
            args.add("-y");
            if (cookie != null && !cookie.isEmpty()) {
                args.add("-headers");
                args.add("Cookie: " + cookie + "\r\n");
            }
            args.addAll(Arrays.asList(
                    "-i", url,
                    "-map", "0:v:0", "-map", "0:a:0?",
                    "-c:v", "libx264", "-preset", "veryfast", "-crf", "23",
                    "-pix_fmt", "yuv420p",
                    "-c:a", "aac", "-b:a", "128k",
                    "-movflags", "+faststart",
                    out.getAbsolutePath()));
            FFmpegSession session = FFmpegKit.executeWithArgumentsAsync(
                    args.toArray(new String[0]),
                    completed -> {
                        transcodeRunning = false;
                        transcodeSessionId = -1;
                        if (ReturnCode.isSuccess(completed.getReturnCode()) && out.length() > 0) {
                            transcoded = true;
                            savedPosition = 0;
                            runOnUiThread(() -> {
                                showOverlay("转码完成，正在加载…", -1);
                                video.setVideoPath(out.getAbsolutePath());
                                video.requestFocus();
                            });
                        } else if (!ReturnCode.isCancel(completed.getReturnCode())) {
                            out.delete();
                            runOnUiThread(() -> {
                                hideOverlay();
                                Toast.makeText(this, "转码失败，无法播放此视频",
                                        Toast.LENGTH_LONG).show();
                                finish();
                            });
                        }
                    },
                    log -> { },
                    statistics -> {
                        double done = statistics.getTime() / 1000.0;
                        if (duration > 0) {
                            int pct = (int) Math.min(99, done * 100 / duration);
                            showOverlay("正在转码 " + pct + "%（" + fmtTime(done)
                                    + " / " + fmtTime(duration) + "）", pct);
                        } else {
                            showOverlay("正在转码 " + fmtTime(done), -1);
                        }
                    });
            transcodeSessionId = session.getSessionId();
        }).start();
    }

    private String fmtTime(double seconds) {
        long s = Math.max(0, (long) seconds);
        return String.format(Locale.US, "%02d:%02d", s / 60, s % 60);
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (video != null && video.isPlaying()) {
            wasPlaying = true;
            savedPosition = video.getCurrentPosition();
            video.pause();
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        immersive();
        if (wasPlaying && video != null) {
            wasPlaying = false;
            video.start();
        }
    }

    @Override
    protected void onDestroy() {
        if (transcodeSessionId >= 0) FFmpegKit.cancel(transcodeSessionId);
        if (video != null) video.stopPlayback();
        super.onDestroy();
    }
}
