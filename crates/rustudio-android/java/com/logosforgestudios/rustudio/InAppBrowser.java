package com.logosforgestudios.rustudio;

import android.app.Activity;
import android.app.Dialog;
import android.app.DownloadManager;
import android.content.Context;
import android.content.res.Resources;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Environment;
import android.text.InputType;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.URLUtil;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;
import android.widget.Toast;

import java.util.ArrayList;

/**
 * STUDIO MOBILE's floating browser: a real WebView (the system's Chromium) in
 * its own small window above the editor. It is a separate window on purpose:
 * the editor is a NativeActivity whose touches go straight to native code, so
 * ordinary views added on top of it would never see a finger. A Dialog has its
 * own input path, and touches outside it still reach the editor.
 *
 * It has tabs, an address bar (a search when the text is not a web address),
 * back / forward / reload, cookies that persist (so a website login stays),
 * downloads, drag by the title bar, resize by the corner, minimise and close.
 * Closing only hides the window; the tabs stay until "close all".
 * Everything runs on the UI thread.
 */
final class InAppBrowser {
    private static final String HOME = "https://www.google.com/";
    private static final int BG = Color.parseColor("#141830");
    private static final int BAR = Color.parseColor("#1c2142");
    private static final int ACCENT = Color.parseColor("#5b5fe0");
    private static final int TEXT = Color.parseColor("#e6e8f5");
    private static final int DIM = Color.parseColor("#8a90b8");

    private static InAppBrowser instance;

    private final Activity activity;
    private final float dp;
    private Dialog dialog;
    private LinearLayout root;
    private FrameLayout webHost;
    private LinearLayout tabRow;
    private EditText urlBar;
    private ProgressBar progress;
    private View body;
    private final ArrayList<Tab> tabs = new ArrayList<>();
    private Tab current;
    private int x, y, w, h;
    private boolean minimized;

    private static final class Tab {
        WebView web;
        TextView label;
        String title = "New tab";
    }

    private InAppBrowser(Activity a) {
        activity = a;
        dp = a.getResources().getDisplayMetrics().density;
    }

    /** Opens the window (or hides it when it is already showing and no url is given). */
    static void toggle(final Activity a, final String url) {
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    if (instance == null || instance.activity != a) {
                        if (instance != null) instance.destroy();
                        instance = new InAppBrowser(a);
                    }
                    instance.toggleInternal(url);
                } catch (Throwable t) {
                    Toast.makeText(a, "Browser: " + t, Toast.LENGTH_LONG).show();
                }
            }
        });
    }

    static void destroyAll(Activity a) {
        if (instance != null && instance.activity == a) {
            instance.destroy();
            instance = null;
        }
    }

    private int px(float v) {
        return Math.round(v * dp);
    }

    private void toggleInternal(String url) {
        boolean showing = dialog != null && dialog.isShowing();
        boolean wantsUrl = url != null && !url.isEmpty();
        if (showing && !wantsUrl) {
            hide();
            return;
        }
        if (dialog == null) build();
        if (tabs.isEmpty()) newTab(wantsUrl ? url : HOME);
        else if (wantsUrl) newTab(url);
        clampToScreen();
        if (!dialog.isShowing()) dialog.show();
        applyGeometry();
    }

    private void hide() {
        hideKeyboard();
        if (dialog != null && dialog.isShowing()) dialog.dismiss();
    }

    private void destroy() {
        hide();
        for (Tab t : tabs) {
            webHostRemove(t);
            t.web.destroy();
        }
        tabs.clear();
        current = null;
        dialog = null;
    }


    // ---- MCP control -----------------------------------------------------
    // The "browser" tool group of the MCP server (off until the person turns
    // it on) drives this window: open an address, list the tabs, read a page's
    // visible text and links, go back / forward / reload, switch and close
    // tabs, show or hide. There is deliberately no "run JavaScript", "click"
    // or "type": the browser may hold the person's logins, and an agent only
    // gets to look at the pages, never to act inside an account.
    // Calls come in on any thread, run on the UI thread, and put their JSON
    // answer into RESULTS for the native side to collect with take().

    private static final java.util.concurrent.ConcurrentHashMap<Integer, String> RESULTS = new java.util.concurrent.ConcurrentHashMap<>();
    private static final java.util.concurrent.atomic.AtomicInteger NEXT_ID = new java.util.concurrent.atomic.AtomicInteger(1);
    private static final int READ_LIMIT = 40000;

    static int request(final Activity a, final String cmd, final String arg) {
        final int id = NEXT_ID.getAndIncrement();
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    if (instance == null || instance.activity != a) {
                        if (instance != null) instance.destroy();
                        instance = new InAppBrowser(a);
                    }
                    instance.handle(cmd, arg == null ? "" : arg, id);
                } catch (Throwable t) {
                    finish(id, error(String.valueOf(t)));
                }
            }
        });
        return id;
    }

    /** The answer for `id` (once), or null while it is still being worked on. */
    static String take(int id) {
        return RESULTS.remove(id);
    }

    private static void finish(int id, String json) {
        RESULTS.put(id, json);
    }

    private static String error(String msg) {
        try {
            return new org.json.JSONObject().put("ok", false).put("error", msg).toString();
        } catch (Throwable t) {
            return "{\"ok\":false}";
        }
    }

    private void ensureOpen() {
        if (dialog == null) build();
        if (tabs.isEmpty()) newTab(HOME);
    }

    private org.json.JSONObject stateJson() throws org.json.JSONException {
        org.json.JSONObject o = new org.json.JSONObject();
        o.put("ok", true);
        o.put("visible", dialog != null && dialog.isShowing());
        org.json.JSONArray arr = new org.json.JSONArray();
        for (int i = 0; i < tabs.size(); i++) {
            Tab t = tabs.get(i);
            org.json.JSONObject j = new org.json.JSONObject();
            j.put("index", i);
            j.put("title", t.title);
            j.put("url", t.web.getUrl() == null ? "" : t.web.getUrl());
            j.put("loading", t.web.getProgress() < 100);
            j.put("active", t == current);
            arr.put(j);
        }
        o.put("tabs", arr);
        return o;
    }

    private void handle(final String cmd, String arg, final int id) throws Exception {
        switch (cmd) {
            case "open":
                toggleInternal(arg);
                finish(id, stateJson().toString());
                return;
            case "show":
                if (dialog == null || !dialog.isShowing()) toggleInternal("");
                finish(id, stateJson().toString());
                return;
            case "hide":
                hide();
                finish(id, stateJson().toString());
                return;
            case "state":
                finish(id, stateJson().toString());
                return;
            case "back":
            case "forward":
            case "reload":
            case "close_tab":
            case "select_tab": {
                if (current == null) {
                    finish(id, error("The browser has no open tab."));
                    return;
                }
                Tab t = current;
                if (cmd.equals("select_tab") || cmd.equals("close_tab")) {
                    int i;
                    try {
                        i = arg.isEmpty() ? tabs.indexOf(current) : Integer.parseInt(arg.trim());
                    } catch (NumberFormatException e) {
                        finish(id, error("\"index\" must be a tab number from browser_state."));
                        return;
                    }
                    if (i < 0 || i >= tabs.size()) {
                        finish(id, error("No tab " + i + "."));
                        return;
                    }
                    t = tabs.get(i);
                    if (cmd.equals("select_tab")) select(t);
                    else closeTab(t);
                } else if (cmd.equals("back")) {
                    if (t.web.canGoBack()) t.web.goBack();
                } else if (cmd.equals("forward")) {
                    if (t.web.canGoForward()) t.web.goForward();
                } else {
                    t.web.reload();
                }
                finish(id, stateJson().toString());
                return;
            }
            case "read": {
                if (dialog == null || tabs.isEmpty() || current == null) {
                    finish(id, error("The browser has no open page. Use browser_open first."));
                    return;
                }
                waitLoaded(current, System.currentTimeMillis() + 15000L, id);
                return;
            }
            default:
                finish(id, error("Unknown browser command: " + cmd));
        }
    }

    /** Waits (up to the deadline) for the page to finish loading, then reads it. */
    private void waitLoaded(final Tab t, final long deadline, final int id) {
        if (!tabs.contains(t)) {
            finish(id, error("The tab was closed."));
            return;
        }
        if (t.web.getProgress() < 100 && System.currentTimeMillis() < deadline) {
            t.web.postDelayed(new Runnable() {
                @Override
                public void run() {
                    waitLoaded(t, deadline, id);
                }
            }, 250);
            return;
        }
        final boolean complete = t.web.getProgress() >= 100;
        final String js = "(function(){var b=document.body;var t=b?b.innerText:'';"
                + "var l=[].slice.call(document.querySelectorAll('a[href]')).slice(0,80).map(function(a){"
                + "return {text:(a.innerText||a.title||'').trim().slice(0,100),href:a.href};});"
                + "return JSON.stringify({url:location.href,title:document.title,text:t.slice(0," + READ_LIMIT + "),"
                + "truncated:t.length>" + READ_LIMIT + ",links:l});})()";
        t.web.evaluateJavascript(js, new android.webkit.ValueCallback<String>() {
            @Override
            public void onReceiveValue(String value) {
                try {
                    // evaluateJavascript hands back a JSON string literal.
                    Object v = new org.json.JSONTokener(value == null ? "null" : value).nextValue();
                    if (!(v instanceof String)) {
                        finish(id, error("The page gave no text."));
                        return;
                    }
                    org.json.JSONObject o = new org.json.JSONObject((String) v);
                    o.put("ok", true);
                    o.put("loaded", complete);
                    finish(id, o.toString());
                } catch (Throwable e) {
                    finish(id, error("Could not read the page: " + e));
                }
            }
        });
    }

    // ---- window ----------------------------------------------------------

    private void screenSize(int[] out) {
        DisplayMetrics m = new DisplayMetrics();
        activity.getWindowManager().getDefaultDisplay().getMetrics(m);
        out[0] = m.widthPixels;
        out[1] = m.heightPixels;
    }

    private void clampToScreen() {
        int[] s = new int[2];
        screenSize(s);
        if (w == 0) {
            w = Math.min(px(460), (int) (s[0] * 0.92f));
            h = (int) (s[1] * 0.62f);
            x = Math.max(0, (s[0] - w) / 2);
            y = px(56);
        }
        w = Math.max(px(260), Math.min(w, s[0]));
        h = Math.max(px(200), Math.min(h, s[1]));
        x = Math.max(0, Math.min(x, s[0] - Math.min(w, px(120))));
        y = Math.max(0, Math.min(y, s[1] - px(48)));
    }

    private void applyGeometry() {
        if (dialog == null) return;
        Window win = dialog.getWindow();
        if (win == null) return;
        WindowManager.LayoutParams lp = win.getAttributes();
        lp.gravity = Gravity.TOP | Gravity.START;
        lp.x = x;
        lp.y = y;
        lp.width = w;
        lp.height = minimized ? ViewGroup.LayoutParams.WRAP_CONTENT : h;
        win.setAttributes(lp);
    }

    private GradientDrawable round(int color, float radiusDp) {
        GradientDrawable g = new GradientDrawable();
        g.setColor(color);
        g.setCornerRadius(px(radiusDp));
        return g;
    }

    private TextView button(String text, final Runnable onClick) {
        TextView b = new TextView(activity);
        b.setText(text);
        b.setTextColor(TEXT);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        b.setGravity(Gravity.CENTER);
        b.setMinWidth(px(34));
        b.setMinHeight(px(34));
        b.setClickable(true);
        b.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                onClick.run();
            }
        });
        return b;
    }

    private void build() {
        dialog = new Dialog(activity, android.R.style.Theme_Material_NoActionBar);
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
        Window win = dialog.getWindow();
        win.setBackgroundDrawable(round(BG, 14));
        win.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        win.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
        win.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING);
        dialog.setCancelable(false);

        root = new LinearLayout(activity);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackground(round(BG, 14));

        // Title bar: drag handle with minimise / close.
        LinearLayout title = new LinearLayout(activity);
        title.setOrientation(LinearLayout.HORIZONTAL);
        title.setGravity(Gravity.CENTER_VERTICAL);
        title.setBackground(round(BAR, 14));
        title.setPadding(px(10), px(2), px(4), px(2));
        TextView name = new TextView(activity);
        name.setText("STUDIO MOBILE Browser");
        name.setTextColor(TEXT);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        title.addView(name, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        title.addView(button("—", new Runnable() {
            public void run() {
                minimized = !minimized;
                body.setVisibility(minimized ? View.GONE : View.VISIBLE);
                applyGeometry();
            }
        }));
        title.addView(button("✕", new Runnable() {
            public void run() {
                hide();
            }
        }));
        title.setOnTouchListener(new View.OnTouchListener() {
            float dx, dy;
            public boolean onTouch(View v, MotionEvent e) {
                switch (e.getActionMasked()) {
                    case MotionEvent.ACTION_DOWN:
                        dx = e.getRawX() - x;
                        dy = e.getRawY() - y;
                        return true;
                    case MotionEvent.ACTION_MOVE:
                        x = (int) (e.getRawX() - dx);
                        y = (int) (e.getRawY() - dy);
                        clampToScreen();
                        applyGeometry();
                        return true;
                }
                return false;
            }
        });
        root.addView(title, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        LinearLayout bodyCol = new LinearLayout(activity);
        bodyCol.setOrientation(LinearLayout.VERTICAL);
        body = bodyCol;

        // Tabs.
        HorizontalScrollView tabScroll = new HorizontalScrollView(activity);
        tabScroll.setHorizontalScrollBarEnabled(false);
        tabRow = new LinearLayout(activity);
        tabRow.setOrientation(LinearLayout.HORIZONTAL);
        tabRow.setPadding(px(6), px(4), px(6), 0);
        tabScroll.addView(tabRow);
        bodyCol.addView(tabScroll, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        // Toolbar.
        LinearLayout bar = new LinearLayout(activity);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(px(4), px(4), px(4), px(4));
        bar.addView(button("◀", new Runnable() {
            public void run() {
                if (current != null && current.web.canGoBack()) current.web.goBack();
            }
        }));
        bar.addView(button("▶", new Runnable() {
            public void run() {
                if (current != null && current.web.canGoForward()) current.web.goForward();
            }
        }));
        bar.addView(button("↻", new Runnable() {
            public void run() {
                if (current != null) current.web.reload();
            }
        }));
        urlBar = new EditText(activity);
        urlBar.setSingleLine(true);
        urlBar.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        urlBar.setImeOptions(EditorInfo.IME_ACTION_GO | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        urlBar.setTextColor(TEXT);
        urlBar.setHintTextColor(DIM);
        urlBar.setHint("Search or type a web address");
        urlBar.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        urlBar.setBackground(round(Color.parseColor("#0d1022"), 10));
        urlBar.setPadding(px(10), px(6), px(10), px(6));
        urlBar.setSelectAllOnFocus(true);
        urlBar.setOnEditorActionListener(new TextView.OnEditorActionListener() {
            public boolean onEditorAction(TextView v, int actionId, android.view.KeyEvent ev) {
                if (actionId == EditorInfo.IME_ACTION_GO || (ev != null && ev.getKeyCode() == android.view.KeyEvent.KEYCODE_ENTER)) {
                    go(urlBar.getText().toString());
                    hideKeyboard();
                    return true;
                }
                return false;
            }
        });
        LinearLayout.LayoutParams ulp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
        ulp.setMargins(px(2), 0, px(2), 0);
        bar.addView(urlBar, ulp);
        bar.addView(button("+", new Runnable() {
            public void run() {
                newTab(HOME);
            }
        }));
        bar.addView(button("⋮", new Runnable() {
            public void run() {
                showMenu();
            }
        }));
        bodyCol.addView(bar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        progress = new ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal);
        progress.setMax(100);
        progress.getProgressDrawable().setColorFilter(ACCENT, android.graphics.PorterDuff.Mode.SRC_IN);
        bodyCol.addView(progress, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, px(3)));

        webHost = new FrameLayout(activity);
        bodyCol.addView(webHost, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        // Resize handle (bottom-right corner).
        TextView grip = new TextView(activity);
        grip.setText("◢");
        grip.setTextColor(DIM);
        grip.setGravity(Gravity.END);
        grip.setPadding(px(8), 0, px(8), px(2));
        grip.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18);
        grip.setOnTouchListener(new View.OnTouchListener() {
            float sx, sy;
            int sw, sh;
            public boolean onTouch(View v, MotionEvent e) {
                switch (e.getActionMasked()) {
                    case MotionEvent.ACTION_DOWN:
                        sx = e.getRawX();
                        sy = e.getRawY();
                        sw = w;
                        sh = h;
                        return true;
                    case MotionEvent.ACTION_MOVE:
                        w = sw + (int) (e.getRawX() - sx);
                        h = sh + (int) (e.getRawY() - sy);
                        clampToScreen();
                        applyGeometry();
                        return true;
                }
                return false;
            }
        });
        bodyCol.addView(grip, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        root.addView(bodyCol, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        dialog.setContentView(root);
    }

    // ---- tabs and navigation ---------------------------------------------

    private void newTab(String url) {
        final Tab t = new Tab();
        t.web = makeWebView(t);
        t.label = new TextView(activity);
        t.label.setSingleLine(true);
        t.label.setEllipsize(android.text.TextUtils.TruncateAt.END);
        t.label.setMaxWidth(px(130));
        t.label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        t.label.setPadding(px(10), px(5), px(10), px(5));
        t.label.setOnClickListener(new View.OnClickListener() {
            public void onClick(View v) {
                select(t);
            }
        });
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        lp.setMargins(0, 0, px(4), 0);
        tabRow.addView(t.label, lp);
        tabs.add(t);
        select(t);
        t.web.loadUrl(normalize(url));
    }

    private void closeTab(Tab t) {
        int i = tabs.indexOf(t);
        if (i < 0) return;
        tabs.remove(t);
        tabRow.removeView(t.label);
        webHostRemove(t);
        t.web.destroy();
        if (tabs.isEmpty()) {
            current = null;
            newTab(HOME);
        } else {
            select(tabs.get(Math.max(0, i - 1)));
        }
    }

    private void webHostRemove(Tab t) {
        if (t.web.getParent() == webHost) webHost.removeView(t.web);
    }

    private void select(Tab t) {
        current = t;
        webHost.removeAllViews();
        webHost.addView(t.web, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        for (Tab o : tabs) {
            boolean on = o == t;
            o.label.setTextColor(on ? TEXT : DIM);
            o.label.setBackground(round(on ? Color.parseColor("#2a3170") : BAR, 8));
        }
        String u = t.web.getUrl();
        urlBar.setText(u == null ? "" : u);
        progress.setProgress(0);
    }

    private void refreshLabel(Tab t) {
        String s = t.title == null || t.title.isEmpty() ? "New tab" : t.title;
        t.label.setText(s);
    }

    /** A web address as typed, or a search for it. */
    static String normalize(String raw) {
        String s = raw == null ? "" : raw.trim();
        if (s.isEmpty()) return HOME;
        if (s.matches("^[a-zA-Z][a-zA-Z0-9+.-]*://.*")) return s;
        if (s.startsWith("about:") || s.startsWith("data:")) return s;
        boolean looksLikeHost = !s.contains(" ") && (s.contains(".") || s.startsWith("localhost"));
        if (looksLikeHost) return "https://" + s;
        return "https://www.google.com/search?q=" + Uri.encode(s);
    }

    private void go(String text) {
        if (current != null) current.web.loadUrl(normalize(text));
    }

    private void showMenu() {
        android.widget.PopupMenu m = new android.widget.PopupMenu(activity, urlBar);
        m.getMenu().add(0, 1, 0, "Close this tab");
        m.getMenu().add(0, 2, 1, "Close all tabs");
        m.getMenu().add(0, 3, 2, "Open in external browser");
        m.getMenu().add(0, 4, 3, "Copy address");
        m.getMenu().add(0, 5, 4, "Desktop site");
        m.setOnMenuItemClickListener(new android.widget.PopupMenu.OnMenuItemClickListener() {
            public boolean onMenuItemClick(android.view.MenuItem it) {
                if (current == null) return true;
                switch (it.getItemId()) {
                    case 1:
                        closeTab(current);
                        break;
                    case 2:
                        for (Tab t : new ArrayList<>(tabs)) {
                            tabRow.removeView(t.label);
                            webHostRemove(t);
                            t.web.destroy();
                        }
                        tabs.clear();
                        current = null;
                        newTab(HOME);
                        break;
                    case 3: {
                        String u = current.web.getUrl();
                        if (u != null) {
                            android.content.Intent i = new android.content.Intent(android.content.Intent.ACTION_VIEW, Uri.parse(u));
                            i.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
                            try { activity.startActivity(i); } catch (Throwable ignored) { }
                        }
                        break;
                    }
                    case 4: {
                        android.content.ClipboardManager cm = (android.content.ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
                        String u = current.web.getUrl();
                        if (cm != null && u != null) cm.setPrimaryClip(android.content.ClipData.newPlainText("address", u));
                        break;
                    }
                    case 5: {
                        WebSettings st = current.web.getSettings();
                        boolean desktop = !st.getUserAgentString().contains("Mobile");
                        st.setUserAgentString(desktop ? mobileUa(st) : desktopUa(st));
                        st.setUseWideViewPort(!desktop);
                        st.setLoadWithOverviewMode(!desktop);
                        current.web.reload();
                        break;
                    }
                }
                return true;
            }
        });
        m.show();
    }

    private void hideKeyboard() {
        try {
            InputMethodManager imm = (InputMethodManager) activity.getSystemService(Context.INPUT_METHOD_SERVICE);
            if (imm != null && urlBar != null) imm.hideSoftInputFromWindow(urlBar.getWindowToken(), 0);
            if (urlBar != null) urlBar.clearFocus();
        } catch (Throwable ignored) { }
    }

    // ---- web view --------------------------------------------------------

    /** The system WebView announces itself with "; wv", which some sign-in pages refuse. */
    private static String mobileUa(WebSettings st) {
        String ua = WebSettings.getDefaultUserAgent(instance.activity);
        return ua.replace("; wv)", ")");
    }

    private static String desktopUa(WebSettings st) {
        String ua = mobileUa(st);
        return ua.replaceAll("\\(Linux; Android[^)]*\\)", "(X11; Linux x86_64)").replace(" Mobile", "");
    }

    private WebView makeWebView(final Tab t) {
        WebView web = new WebView(activity);
        WebSettings st = web.getSettings();
        st.setJavaScriptEnabled(true);
        st.setDomStorageEnabled(true);
        st.setDatabaseEnabled(true);
        st.setSupportZoom(true);
        st.setBuiltInZoomControls(true);
        st.setDisplayZoomControls(false);
        st.setLoadWithOverviewMode(true);
        st.setUseWideViewPort(true);
        st.setMediaPlaybackRequiresUserGesture(true);
        st.setSupportMultipleWindows(false);
        st.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE);
        st.setUserAgentString(WebSettings.getDefaultUserAgent(activity).replace("; wv)", ")"));
        CookieManager cm = CookieManager.getInstance();
        cm.setAcceptCookie(true);
        cm.setAcceptThirdPartyCookies(web, true);
        web.setBackgroundColor(Color.WHITE);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView v, android.webkit.WebResourceRequest r) {
                String u = r.getUrl().toString();
                if (u.startsWith("http://") || u.startsWith("https://") || u.startsWith("about:") || u.startsWith("data:") || u.startsWith("blob:")) {
                    return false;
                }
                // intent:, market:, mailto: and so on go to the system.
                try {
                    android.content.Intent i = new android.content.Intent(android.content.Intent.ACTION_VIEW, r.getUrl());
                    i.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
                    activity.startActivity(i);
                } catch (Throwable ignored) { }
                return true;
            }

            @Override
            public void onPageFinished(WebView v, String url) {
                CookieManager.getInstance().flush();
                if (t == current && url != null && !urlBar.hasFocus()) urlBar.setText(url);
            }
        });
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onProgressChanged(WebView v, int p) {
                if (t == current) progress.setProgress(p == 100 ? 0 : p);
            }

            @Override
            public void onReceivedTitle(WebView v, String title) {
                t.title = title;
                refreshLabel(t);
            }
        });
        web.setDownloadListener(new android.webkit.DownloadListener() {
            @Override
            public void onDownloadStart(String url, String ua, String cd, String mime, long len) {
                try {
                    DownloadManager.Request rq = new DownloadManager.Request(Uri.parse(url));
                    rq.setMimeType(mime);
                    String cookie = CookieManager.getInstance().getCookie(url);
                    if (cookie != null) rq.addRequestHeader("Cookie", cookie);
                    rq.addRequestHeader("User-Agent", ua);
                    rq.setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED);
                    rq.setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, URLUtil.guessFileName(url, cd, mime));
                    ((DownloadManager) activity.getSystemService(Context.DOWNLOAD_SERVICE)).enqueue(rq);
                    Toast.makeText(activity, "Downloading to Downloads…", Toast.LENGTH_SHORT).show();
                } catch (Throwable e) {
                    Toast.makeText(activity, "Download failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
                }
            }
        });
        return web;
    }
}
