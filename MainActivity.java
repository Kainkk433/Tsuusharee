package com.anymonit;
import android.app.Activity;
import android.content.SharedPreferences;
import android.graphics.*;
import android.os.Bundle;
import android.view.*;
import android.widget.*;
import java.io.*;
import java.net.*;
import java.util.concurrent.*;

public class MainActivity extends Activity {
  SharedPreferences prefs; ImageView screen; LinearLayout form; TextView msg;
  final ExecutorService out = Executors.newSingleThreadExecutor();
  volatile OutputStream os; volatile boolean running = true; volatile Thread net;

  @Override public void onCreate(Bundle b) {
    super.onCreate(b);
    getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    prefs = getSharedPreferences("a", 0);
    FrameLayout root = new FrameLayout(this);
    screen = new ImageView(this);
    form = new LinearLayout(this); form.setOrientation(LinearLayout.VERTICAL); form.setPadding(60,60,60,60);
    final EditText ip = field("IP do PC (vazio se for só cabo)", prefs.getString("ip",""));
    final EditText port = field("Porta", prefs.getString("port","5599"));
    final EditText token = field("Token de 6 números", "");
    Button go = new Button(this); go.setText("Conectar"); form.addView(go);
    msg = new TextView(this); form.addView(msg);
    root.addView(screen); root.addView(form); setContentView(root);
    go.setOnClickListener(v -> {
      prefs.edit().putString("ip", ip.getText().toString().trim()).putString("port", port.getText().toString().trim())
        .remove("key").apply();
      start(token.getText().toString().trim());
    });
    screen.setOnTouchListener((v, e) -> {
      int a = e.getActionMasked();
      char t = a == 0 ? 'D' : a == 2 ? 'M' : (a == 1 || a == 3) ? 'U' : 0;
      if (t == 0 || screen.getDrawable() == null) return true;
      Matrix m = new Matrix(); screen.getImageMatrix().invert(m);
      float[] p = { e.getX(), e.getY() }; m.mapPoints(p);
      send(t + " " + clamp(p[0] / screen.getDrawable().getIntrinsicWidth()) + " " + clamp(p[1] / screen.getDrawable().getIntrinsicHeight()));
      return true;
    });
    if (prefs.contains("key")) start(null);
  }
  int clamp(float f) { return (int)(Math.max(0, Math.min(1, f)) * 10000); }
  EditText field(String hint, String v) { EditText e = new EditText(this); e.setHint(hint); e.setText(v); e.setSingleLine(); form.addView(e); return e; }
  void send(String s) {
    final OutputStream o = os;
    if (o != null) out.execute(() -> { try { o.write((s + "\n").getBytes()); } catch (IOException ignored) {} });
  }
  void show(String text) {
    runOnUiThread(() -> { form.setVisibility(View.VISIBLE); screen.setImageDrawable(null); msg.setText(text); });
  }
  void start(String token) {
    if (net != null) net.interrupt();
    net = new Thread(() -> {
      String first = token;
      while (running && net == Thread.currentThread()) {
        String key = prefs.getString("key", null), pass = key != null ? key : first;
        if (pass == null) return;
        for (String host : new String[]{"127.0.0.1", prefs.getString("ip","")}) {
          if (host.isEmpty()) continue;
          try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(host, Integer.parseInt(prefs.getString("port","5599"))), 1500);
            s.setTcpNoDelay(true); s.setSoTimeout(8000);
            DataInputStream in = new DataInputStream(new BufferedInputStream(s.getInputStream()));
            s.getOutputStream().write((pass + "\n").getBytes());
            String r = in.readLine();
            if ("NO".equals(r)) { prefs.edit().remove("key").apply(); show("Token inválido, digite o do PC"); return; }
            if (r == null || !r.startsWith("OK ")) continue;
            prefs.edit().putString("key", r.substring(3)).apply();
            os = s.getOutputStream();
            while (running && net == Thread.currentThread()) {
              int n = in.readInt();
              if (n == 0) { running = false; runOnUiThread(() -> finishAndRemoveTask()); return; }
              byte[] data = new byte[n]; in.readFully(data);
              Bitmap bmp = BitmapFactory.decodeByteArray(data, 0, n);
              runOnUiThread(() -> draw(bmp));
              send("A");
            }
          } catch (Exception e) { show("Procurando o PC..."); }
          os = null;
        }
        try { Thread.sleep(1000); } catch (InterruptedException e) { return; }
      }
    });
    net.start();
  }
  void draw(Bitmap b) {
    if (b == null) return;
    int o = b.getWidth() > b.getHeight() ? 6 : 7; // paisagem ou retrato pelo sensor
    if (getRequestedOrientation() != o) setRequestedOrientation(o);
    form.setVisibility(View.GONE);
    getWindow().getDecorView().setSystemUiVisibility(5894); // tela cheia imersiva
    screen.setImageBitmap(b);
  }
  @Override protected void onDestroy() { running = false; super.onDestroy(); }
}
