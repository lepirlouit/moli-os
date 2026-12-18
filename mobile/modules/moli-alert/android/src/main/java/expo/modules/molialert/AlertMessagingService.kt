package expo.modules.molialert

import android.content.Intent
import com.google.firebase.messaging.RemoteMessage
import expo.modules.notifications.service.ExpoFirebaseMessagingService

/**
 * Every push of the app comes here first (priority above expo-notifications'
 * own service): an alert from the house opens Moli, a wake-up call rings
 * ([WakeService]) until the person or the house stops it; anything else, and the
 * token, stay expo-notifications' business.
 */
class AlertMessagingService : ExpoFirebaseMessagingService() {
  /**
   * A push with a title reaches the phone as a « notification » message: with
   * the app in the background, Firebase shows it itself and never calls
   * [onMessageReceived]. For the house's own kinds, the title and the text
   * move to the data and the marks of a notification go, so that it comes to us.
   */
  override fun handleIntent(intent: Intent) {
    val extras = intent.extras
    val body = extras?.getString("body")
    if (extras != null && body != null && Alert.kind(mapOf("body" to body)) in OURS) {
      for ((key, name) in listOf("title" to "title", "message" to "body")) {
        if (extras.getString(key) != null) continue
        val text = PREFIXES.firstNotNullOfOrNull { extras.getString(it + name) } ?: continue
        intent.putExtra(key, text)
      }
      for (key in extras.keySet().toList()) {
        if (PREFIXES.any { key.startsWith(it) }) intent.removeExtra(key)
      }
    }
    super.handleIntent(intent)
  }

  override fun onMessageReceived(remoteMessage: RemoteMessage) {
    val data = remoteMessage.data
    if (remoteMessage.notification == null) {
      val title = data["title"] ?: "Moli"
      val text = data["message"] ?: ""
      when (Alert.kind(data)) {
        "alert" -> return Alert.show(this, title, text)
        "wake" -> return WakeService.start(this, title, text)
        "wake_stop" -> return WakeService.stop(this)
      }
    }
    super.onMessageReceived(remoteMessage)
  }

  private companion object {
    val OURS = setOf("alert", "wake", "wake_stop")
    /** How Firebase names a notification's fields. */
    val PREFIXES = listOf("gcm.n.", "gcm.notification.")
  }
}
