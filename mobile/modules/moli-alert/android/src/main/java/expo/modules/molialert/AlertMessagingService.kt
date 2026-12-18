package expo.modules.molialert

import com.google.firebase.messaging.RemoteMessage
import expo.modules.notifications.service.ExpoFirebaseMessagingService

/**
 * Every push of the app comes here first (priority above expo-notifications'
 * own service): an alert from the house opens Moli, a wake-up call rings
 * ([WakeService]) until the person or the house stops it; anything else, and the
 * token, stay expo-notifications' business.
 */
class AlertMessagingService : ExpoFirebaseMessagingService() {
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
}
