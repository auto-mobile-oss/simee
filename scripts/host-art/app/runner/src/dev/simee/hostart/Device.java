package dev.simee.hostart;

import android.content.res.Configuration;
import android.os.LocaleList;
import android.view.Display;
import android.view.DisplayInfo;

/** The virtual device the app is on: one built-in display and the configuration that goes with it. */
final class Device {
  final int width;
  final int height;
  final int density;

  Device(int width, int height, int density) {
    this.width = width;
    this.height = height;
    this.density = density;
  }

  int dp(int px) {
    return Math.round(px * 160f / density);
  }

  Configuration configuration() {
    Configuration c = new Configuration();
    c.fontScale = 1f;
    c.setLocales(LocaleList.forLanguageTags("en-US"));
    c.screenWidthDp = dp(width);
    c.screenHeightDp = dp(height);
    c.smallestScreenWidthDp = Math.min(c.screenWidthDp, c.screenHeightDp);
    c.densityDpi = density;
    c.orientation = height >= width ? Configuration.ORIENTATION_PORTRAIT : Configuration.ORIENTATION_LANDSCAPE;
    c.screenLayout = Configuration.SCREENLAYOUT_SIZE_NORMAL | Configuration.SCREENLAYOUT_LONG_YES
        | Configuration.SCREENLAYOUT_LAYOUTDIR_LTR;
    c.touchscreen = Configuration.TOUCHSCREEN_FINGER;
    c.keyboard = Configuration.KEYBOARD_NOKEYS;
    c.keyboardHidden = Configuration.KEYBOARDHIDDEN_YES;
    c.hardKeyboardHidden = Configuration.HARDKEYBOARDHIDDEN_YES;
    c.navigation = Configuration.NAVIGATION_NONAV;
    c.navigationHidden = Configuration.NAVIGATIONHIDDEN_YES;
    c.uiMode = Configuration.UI_MODE_TYPE_NORMAL | Configuration.UI_MODE_NIGHT_NO;
    c.windowConfiguration.setBounds(new android.graphics.Rect(0, 0, width, height));
    c.windowConfiguration.setMaxBounds(new android.graphics.Rect(0, 0, width, height));
    c.windowConfiguration.setAppBounds(new android.graphics.Rect(0, 0, width, height));
    c.windowConfiguration.setWindowingMode(1);
    return c;
  }

  DisplayInfo displayInfo() {
    DisplayInfo d = new DisplayInfo();
    d.name = "Built-in screen";
    d.uniqueId = "local:0";
    d.type = Display.TYPE_INTERNAL;
    d.flags = Display.FLAG_SUPPORTS_PROTECTED_BUFFERS | Display.FLAG_TRUSTED;
    d.layerStack = 0;
    d.appWidth = width;
    d.appHeight = height;
    d.smallestNominalAppWidth = width;
    d.smallestNominalAppHeight = width;
    d.largestNominalAppWidth = height;
    d.largestNominalAppHeight = height;
    d.logicalWidth = width;
    d.logicalHeight = height;
    d.rotation = 0;
    d.modeId = 1;
    d.defaultModeId = 1;
    Display.Mode mode = new Display.Mode(1, width, height, 60f);
    d.supportedModes = new Display.Mode[] {mode};
    d.appsSupportedModes = new Display.Mode[] {mode};
    d.renderFrameRate = 60f;
    d.supportedRefreshRates = new float[] {60f};
    d.colorMode = 0;
    d.supportedColorModes = new int[] {0};
    d.logicalDensityDpi = density;
    d.physicalXDpi = density;
    d.physicalYDpi = density;
    d.appVsyncOffsetNanos = 0;
    d.presentationDeadlineNanos = Vsync.INTERVAL_NS;
    d.state = Display.STATE_ON;
    d.committedState = Display.STATE_ON;
    d.ownerUid = 1000;
    d.ownerPackageName = "android";
    return d;
  }
}
