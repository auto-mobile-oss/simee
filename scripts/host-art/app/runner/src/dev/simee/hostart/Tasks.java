package dev.simee.hostart;

import android.app.IActivityClientController;
import android.app.IApplicationThread;
import android.app.ResultInfo;
import android.app.servertransaction.ActivityResultItem;
import android.app.servertransaction.ClientTransaction;
import android.app.servertransaction.ClientTransactionItem;
import android.app.servertransaction.DestroyActivityItem;
import android.app.servertransaction.LaunchActivityItem;
import android.app.servertransaction.PauseActivityItem;
import android.app.servertransaction.ResumeActivityItem;
import android.app.servertransaction.StopActivityItem;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.os.Binder;
import android.os.IBinder;
import android.window.ActivityWindowInfo;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * What the activity task manager does for one app in one task: keep the stack of Activities and
 * send the app the same ClientTransactions it would (launch, resume, pause, stop, destroy) through
 * the app's real ApplicationThread. The app's ActivityThread cannot tell a device from this.
 */
final class Tasks {
  private Tasks() {}

  /** One Activity record. */
  static final class Rec {
    final IBinder token = new Binder();
    final ActivityInfo info;
    final Intent intent;
    final Rec caller;
    final int requestCode;
    final int ident;
    boolean finishing;

    Rec(ActivityInfo info, Intent intent, Rec caller, int requestCode, int ident) {
      this.info = info;
      this.intent = intent;
      this.caller = caller;
      this.requestCode = requestCode;
      this.ident = ident;
    }
  }

  private static final List<Rec> STACK = new ArrayList<>();
  private static int nextIdent = 1;
  private static IApplicationThread thread;
  private static Apk apk;
  private static Configuration config;
  private static IActivityClientController controller;

  static void init(IApplicationThread t, Apk a, Configuration c, IActivityClientController cc) {
    thread = t;
    apk = a;
    config = c;
    controller = cc;
  }

  static synchronized Rec top() {
    for (int i = STACK.size() - 1; i >= 0; i--) {
      if (!STACK.get(i).finishing) return STACK.get(i);
    }
    return null;
  }

  static synchronized Rec find(IBinder token) {
    for (Rec r : STACK) {
      if (r.token == token) return r;
    }
    return null;
  }

  static synchronized int depth() {
    int n = 0;
    for (Rec r : STACK) if (!r.finishing) n++;
    return n;
  }

  private static void send(ClientTransactionItem... items) {
    ClientTransaction t = new ClientTransaction(thread);
    for (ClientTransactionItem i : items) t.addTransactionItem(i);
    try {
      thread.scheduleTransaction(t);
    } catch (android.os.RemoteException e) {
      throw new IllegalStateException(e);
    }
  }

  /** Starts `intent` on top of the stack, as ActivityTaskManager.startActivity would. */
  static synchronized Rec start(Intent intent, IBinder resultTo, int requestCode) {
    ActivityInfo ai;
    if (intent.getComponent() != null) {
      ai = apk.activity(intent.getComponent());
    } else {
      throw new Fakes.Unanswered("host-art: an implicit Intent (" + intent + ") needs a package manager query; only explicit ones are answered");
    }
    Rec caller = resultTo == null ? null : find(resultTo);
    Rec r = new Rec(ai, intent, caller, requestCode, nextIdent++);
    Rec below = top();
    if (below != null) send(new PauseActivityItem(below.token, false, false, false, false));
    STACK.add(r);
    Log.i("launch " + ai.name + " (stack " + depth() + ")");
    send(launchItem(r), new ResumeActivityItem(r.token, true, false));
    if (below != null) send(new StopActivityItem(below.token));
    return r;
  }

  private static LaunchActivityItem launchItem(Rec r) {
    return new LaunchActivityItem(
        r.token,
        new Intent(r.intent),
        r.ident,
        r.info,
        new Configuration(config),
        new Configuration(),
        0,
        r.caller != null ? r.caller.info.packageName : null,
        null,
        -1,
        null,
        null,
        null,
        null,
        null,
        true,
        null,
        new Binder(),
        controller,
        new Binder(),
        false,
        null,
        new Binder(),
        new ActivityWindowInfo());
  }

  /** The Activity asked to finish (Activity.finish, the Back key): pause, show the one below, stop, destroy. */
  static synchronized boolean finish(IBinder token, int resultCode, Intent data) {
    Rec r = find(token);
    if (r == null || r.finishing) return false;
    r.finishing = true;
    Rec below = top();
    Log.i("finish " + r.info.name + (below != null ? ", back to " + below.info.name : ", the task is empty"));
    send(new PauseActivityItem(r.token, true, false, false, false));
    if (r.caller != null && r.requestCode >= 0) {
      List<ResultInfo> results = Collections.singletonList(new ResultInfo(null, r.requestCode, resultCode, data));
      send(new ActivityResultItem(r.caller.token, results));
    }
    if (below != null) send(new ResumeActivityItem(below.token, false, false));
    send(new StopActivityItem(r.token));
    send(new DestroyActivityItem(r.token, true));
    return true;
  }

  static synchronized void destroyed(IBinder token) {
    Rec r = find(token);
    if (r != null) STACK.remove(r);
    if (top() == null) Log.i("no activities left");
  }
}
