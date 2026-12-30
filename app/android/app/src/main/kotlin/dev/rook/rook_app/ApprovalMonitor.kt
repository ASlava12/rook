package dev.rook.rook_app

import android.app.*
import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

// Explicit, user-visible, time-limited synchronization. No stored subscriptions,
// chat metadata, or decision path. Stop on process death or replacement.
class ApprovalMonitor : Service() {
    companion object {
        private const val CHANNEL = "approval_sync_v1"
        private const val WAITING = "approval_waiting_v1"
        private const val SYNC = 811
        internal const val ALERT = 812
        private const val HOUR = 3600000L
        private val keys = listOf("host","port","pin","id","peer","remoteOnly")
        private class Watch(val args: Map<String,Any>, val end: Long)
        @Volatile private var current: Watch? = null

        internal fun route(args: Map<*,*>): Map<String,Any> {
            val result = keys.mapNotNull { key -> args[key]?.let {key to it} }.toMap()
            require(result["id"] is String && result["host"] is String &&
                result["port"] is Int && result["pin"] is String)
            return result
        }
        internal fun seconds(reply: String): Int {
            val body = JSONObject(reply)
            require(body.length()==1)
            return (body.get("seconds") as Int).also { require(it in 0..300) }
        }
        fun allowed(ctx: Context): Boolean {
            val manager = ctx.getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel(CHANNEL,"Проверка разрешений",NotificationManager.IMPORTANCE_LOW))
            manager.createNotificationChannel(NotificationChannel(WAITING,"Запросы разрешений",NotificationManager.IMPORTANCE_HIGH))
            return manager.areNotificationsEnabled() && listOf(CHANNEL,WAITING).all {
                (manager.getNotificationChannel(it)?.importance ?: 0)>0
            } && ctx.getSystemService(KeyguardManager::class.java).isDeviceSecure
        }
        fun watching(args: Map<*,*>): Boolean {
            val w = current ?: return false
            return w.end > SystemClock.elapsedRealtime() && w.args == route(args)
        }
        fun start(ctx: Context, args: Map<*,*>) {
            check(allowed(ctx))
            val watch = Watch(route(args), SystemClock.elapsedRealtime()+HOUR)
            current = watch
            try {
                ctx.startForegroundService(Intent(ctx,ApprovalMonitor::class.java))
            } catch (e: Exception) {
                current = null
                throw e
            }
        }
        fun stop(ctx: Context, args: Map<*,*>) {
            if (watching(args)) {
                current = null
                ctx.stopService(Intent(ctx,ApprovalMonitor::class.java))
            }
        }
    }

    private val worker = Executors.newSingleThreadScheduledExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var running: Watch? = null
    private val manager by lazy { getSystemService(NotificationManager::class.java) }
    private fun notification(alert: Boolean, timeout: Long): Notification {
        val content = PendingIntent.getActivity(this,0,Intent(this,MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),PendingIntent.FLAG_IMMUTABLE)
        val builder = Notification.Builder(this,if(alert) WAITING else CHANNEL)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("Rook").setContentIntent(content)
            .setOnlyAlertOnce(true).setLocalOnly(true).setVisibility(Notification.VISIBILITY_SECRET)
        if (alert) {
            builder.setContentText("В чате ожидается решение").setTimeoutAfter(timeout)
        } else {
            val stop = PendingIntent.getService(this,1,Intent(this,ApprovalMonitor::class.java)
                .setAction("stop"),PendingIntent.FLAG_IMMUTABLE)
            builder.setContentText("Проверка запросов разрешений · до 1 часа").setOngoing(true)
                .addAction(Notification.Action.Builder(null as android.graphics.drawable.Icon?, "Остановить",stop).build())
        }
        return builder.build()
    }

    private fun finish() {
        if (current === running) current = null
        running = null
        manager.cancel(ALERT)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }
    private fun checkWatch(w: Watch) {
        check(current === w && SystemClock.elapsedRealtime()<w.end && allowed(this))
    }
    private fun poll(w: Watch) {
        if (current !== w) return
        val started = SystemClock.elapsedRealtime()
        val response = runCatching {
            Controller.request("sessions",w.args + ("body" to """{"op":"approval_status"}"""),applicationContext) {
                checkWatch(w)
            }
        }.getOrNull()
        main.post {
            if (current !== w || running !== w) return@post
            if (runCatching { checkWatch(w) }.isFailure) {
                finish()
                return@post
            }
            if (response != null) {
                val seconds = runCatching { seconds(response) }.getOrNull()
                if (seconds == null) {
                    finish()
                    return@post
                }
                val remaining = minOf(w.end,started + seconds*1000L) - SystemClock.elapsedRealtime()
                if (remaining > 0) manager.notify(ALERT, notification(true, remaining))
                else manager.cancel(ALERT)
            }
            worker.schedule({poll(w)},20,TimeUnit.SECONDS)
        }
    }
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val w = current
        if (intent?.action=="stop" || w == null) {
            current = null
            finish()
            return START_NOT_STICKY
        }
        if (running === w) return START_NOT_STICKY
        running = w
        manager.cancel(ALERT)
        try {
            startForeground(SYNC,notification(false,0))
            main.postDelayed({if (current === w) finish()},(w.end-SystemClock.elapsedRealtime()).coerceAtLeast(0))
            worker.execute {poll(w)}
        } catch (_:Exception) {
            finish()
        }
        return START_NOT_STICKY
    }
    override fun onTimeout(startId: Int, fgsType: Int) = finish()
    override fun onBind(intent: Intent?) = null
    override fun onDestroy() {
        if (current === running) current = null
        running = null
        main.removeCallbacksAndMessages(null)
        worker.shutdownNow()
        manager.cancel(ALERT)
        super.onDestroy()
    }
}
