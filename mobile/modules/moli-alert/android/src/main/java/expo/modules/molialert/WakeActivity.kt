package expo.modules.molialert

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.WindowManager

/** What [WakeService] says, over the lock screen, and the one button that
 *  stops it. Nothing of the house shows here, so nothing to unlock. */
class WakeActivity : Activity() {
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

  private fun show(intent: Intent) {
    if (!WakeService.running) {
      finish()
      return
    }
    WakeService.onStopped = { finish() }
    setContentView(
      messageScreen(
        this,
        intent.getStringExtra(Alert.EXTRA_TITLE) ?: "Moli",
        intent.getStringExtra(Alert.EXTRA_TEXT) ?: "",
        listOf(ScreenButton(getString(R.string.moli_wake_awake), true) { WakeService.stop(this) }),
      ),
    )
  }

  override fun onDestroy() {
    WakeService.onStopped = null
    super.onDestroy()
  }
}
