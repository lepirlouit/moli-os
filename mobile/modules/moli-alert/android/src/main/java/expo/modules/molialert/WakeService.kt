package expo.modules.molialert

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.MediaPlayer
import android.media.RingtoneManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener

/**
 * The house wakes someone up (`moli: wake` in the push): the message is said
 * aloud, again and again, on the alarm's volume turned all the way up, until
 * « I'm awake » is touched (in the notification, or full screen when the
 * phone is locked). The phone does it alone: once the push is there, neither
 * the house nor the network can let the person sleep.
 *
 * Without a voice on the phone, its alarm sound rings instead.
 */
class WakeService : Service() {
  private val handler = Handler(Looper.getMainLooper())
  private var text = ""
  private var voice: TextToSpeech? = null
  private var player: MediaPlayer? = null
  private var lock: PowerManager.WakeLock? = null
  /** The alarm's volume before we raised it. */
  private var volume: Int? = null
  private val end = Runnable { stopSelf() }
  private val again = Runnable { speak() }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (intent == null || intent.action == ACTION_STOP) {
      stopSelf()
      return START_NOT_STICKY
    }
    val title = intent.getStringExtra(Alert.EXTRA_TITLE) ?: "Moli"
    text = intent.getStringExtra(Alert.EXTRA_TEXT) ?: title
    val notification = notification(title)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
    } else {
      startForeground(NOTIFICATION_ID, notification)
    }
    handler.removeCallbacks(end)
    handler.postDelayed(end, LONGEST_MS)
    // A second push while it rings only changes what is said.
    if (!running) {
      running = true
      begin()
    }
    return START_NOT_STICKY
  }

  private fun begin() {
    lock = getSystemService(PowerManager::class.java)
      ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "moli:wake")
      ?.apply { acquire(LONGEST_MS) }
    getSystemService(AudioManager::class.java)?.let { audio ->
      try {
        volume = audio.getStreamVolume(AudioManager.STREAM_ALARM)
        audio.setStreamVolume(AudioManager.STREAM_ALARM, audio.getStreamMaxVolume(AudioManager.STREAM_ALARM), 0)
      } catch (_: SecurityException) {
        // « Do not disturb » forbids it: said at the volume it has.
      }
    }
    voice = TextToSpeech(this) { status -> handler.post { ready(status) } }
  }

  private fun ready(status: Int) {
    val voice = voice ?: return
    if (status != TextToSpeech.SUCCESS) {
      ring()
      return
    }
    voice.setAudioAttributes(sound(AudioAttributes.CONTENT_TYPE_SPEECH))
    voice.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
      override fun onStart(id: String?) = Unit

      override fun onDone(id: String?) {
        handler.postDelayed(again, PAUSE_MS)
      }

      @Deprecated("Deprecated in Java")
      override fun onError(id: String?) {
        handler.post { ring() }
      }
    })
    speak()
  }

  private fun speak() {
    if (voice?.speak(text, TextToSpeech.QUEUE_FLUSH, null, "wake") != TextToSpeech.SUCCESS) ring()
  }

  /** The phone's own alarm sound, over and over. */
  private fun ring() {
    if (!running || player != null) return
    val uri = RingtoneManager.getActualDefaultRingtoneUri(this, RingtoneManager.TYPE_ALARM)
      ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION)
    try {
      player = MediaPlayer().apply {
        setAudioAttributes(sound(AudioAttributes.CONTENT_TYPE_SONIFICATION))
        setDataSource(this@WakeService, uri)
        isLooping = true
        prepare()
        start()
      }
    } catch (_: Exception) {
      // Nothing to play: the notification vibrates and stays.
    }
  }

  private fun sound(type: Int) =
    AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_ALARM).setContentType(type).build()

  override fun onDestroy() {
    running = false
    handler.removeCallbacksAndMessages(null)
    voice?.run {
      stop()
      shutdown()
    }
    voice = null
    player?.release()
    player = null
    volume?.let {
      try {
        getSystemService(AudioManager::class.java)?.setStreamVolume(AudioManager.STREAM_ALARM, it, 0)
      } catch (_: SecurityException) {
        // As above.
      }
    }
    lock?.let { if (it.isHeld) it.release() }
    onStopped?.invoke()
    super.onDestroy()
  }

  private fun notification(title: String): Notification {
    val immutable = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    val stop = PendingIntent.getService(this, 1, Intent(this, WakeService::class.java).setAction(ACTION_STOP), immutable)
    val open = PendingIntent.getActivity(
      this,
      1,
      Intent(this, WakeActivity::class.java)
        .putExtra(Alert.EXTRA_TITLE, title)
        .putExtra(Alert.EXTRA_TEXT, text)
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP),
      immutable,
    )
    val builder =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        channel()
        Notification.Builder(this, CHANNEL)
      } else {
        @Suppress("DEPRECATION")
        Notification.Builder(this).setPriority(Notification.PRIORITY_MAX)
      }
    return builder
      .setSmallIcon(Alert.icon(this))
      .setColor(0xFFE8B931.toInt())
      .setContentTitle(title)
      .setContentText(text)
      .setStyle(Notification.BigTextStyle().bigText(text))
      .setCategory(Notification.CATEGORY_ALARM)
      .setVisibility(Notification.VISIBILITY_PUBLIC)
      .setOngoing(true)
      .setContentIntent(open)
      .setFullScreenIntent(open, true)
      // Swiped away (Android 14+ allows it): as good as « I'm awake ».
      .setDeleteIntent(stop)
      .addAction(Notification.Action.Builder(null, getString(R.string.moli_wake_awake), stop).build())
      .build()
  }

  /** Silent: the voice is the sound. */
  private fun channel() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val manager = getSystemService(NotificationManager::class.java) ?: return
    if (manager.getNotificationChannel(CHANNEL) != null) return
    manager.createNotificationChannel(
      NotificationChannel(CHANNEL, getString(R.string.moli_wake_channel), NotificationManager.IMPORTANCE_HIGH).apply {
        description = getString(R.string.moli_wake_channel_about)
        enableVibration(true)
        vibrationPattern = longArrayOf(0, 600, 300, 600, 300, 600)
        lockscreenVisibility = Notification.VISIBILITY_PUBLIC
        setSound(null, null)
      },
    )
  }

  companion object {
    private const val CHANNEL = "moli_wake"
    private const val NOTIFICATION_ID = 7462
    private const val ACTION_STOP = "expo.modules.molialert.AWAKE"
    /** Between two times the message is said. */
    private const val PAUSE_MS = 8_000L
    /** Nobody there: it does not ring all day. */
    private const val LONGEST_MS = 60 * 60_000L

    /** Whether it rings now, and who wants to know when it stops. */
    @Volatile var running = false
      private set
    var onStopped: (() -> Unit)? = null

    fun start(context: Context, title: String, text: String) {
      val intent = Intent(context, WakeService::class.java)
        .putExtra(Alert.EXTRA_TITLE, title)
        .putExtra(Alert.EXTRA_TEXT, text)
      try {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) context.startForegroundService(intent) else context.startService(intent)
      } catch (_: Exception) {
        // Android refuses it (a push it did not hurry): at least an alert.
        Alert.show(context, title, text)
      }
    }

    fun stop(context: Context) {
      context.stopService(Intent(context, WakeService::class.java))
    }
  }
}
