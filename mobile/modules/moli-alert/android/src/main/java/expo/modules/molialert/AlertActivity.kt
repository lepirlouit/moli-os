package expo.modules.molialert

import android.app.Activity
import android.app.KeyguardManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.WindowManager

/**
 * What an alert opens. Phone unlocked: Moli straight away (its page shows
 * the alarm popup). Locked: what happened, over the lock screen, and « Open
 * Moli », which asks to unlock first; Moli itself never shows over the lock
 * screen (its tiles open the gate). Gone by itself after a minute.
 */
class AlertActivity : Activity() {
  private val handler = Handler(Looper.getMainLooper())
  private val done = Runnable { finish() }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
      setShowWhenLocked(true)
      setTurnScreenOn(true)
    } else {
      @Suppress("DEPRECATION")
      window.addFlags(WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED or WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON)
    }
    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    show(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    show(intent)
  }

  override fun onDestroy() {
    handler.removeCallbacks(done)
    super.onDestroy()
  }

  private fun show(intent: Intent) {
    val keyguard = getSystemService(KeyguardManager::class.java)
    if (keyguard == null || !keyguard.isKeyguardLocked) {
      openMoli()
      return
    }
    setContentView(
      messageScreen(
        this,
        intent.getStringExtra(Alert.EXTRA_TITLE) ?: "Moli",
        intent.getStringExtra(Alert.EXTRA_TEXT) ?: "",
        listOf(
          ScreenButton(getString(R.string.moli_alert_open), true) { unlockThenOpen() },
          ScreenButton(getString(R.string.moli_alert_dismiss), false) { dismiss() },
        ),
      ),
    )
    handler.removeCallbacks(done)
    handler.postDelayed(done, Alert.SHOWN_MS)
  }

  private fun unlockThenOpen() {
    val keyguard = getSystemService(KeyguardManager::class.java)
    if (keyguard == null || !keyguard.isKeyguardLocked) {
      openMoli()
      return
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      keyguard.requestDismissKeyguard(
        this,
        object : KeyguardManager.KeyguardDismissCallback() {
          override fun onDismissSucceeded() = openMoli()
        },
      )
    } else {
      @Suppress("DEPRECATION")
      window.addFlags(WindowManager.LayoutParams.FLAG_DISMISS_KEYGUARD)
      openMoli()
    }
  }

  private fun openMoli() {
    Alert.cancel(this)
    packageManager.getLaunchIntentForPackage(packageName)?.let {
      it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED)
      startActivity(it)
    }
    finish()
  }

  private fun dismiss() {
    Alert.cancel(this)
    finish()
  }
}
