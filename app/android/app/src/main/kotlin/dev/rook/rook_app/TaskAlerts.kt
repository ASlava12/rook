package dev.rook.rook_app

import android.app.*
import android.app.job.*
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

internal object TaskAlerts {
    private const val JOB = 801
    private const val CHANNEL = "task_status_v1"
    private const val DAY = 86400L
    private val active = setOf("pending","queued","running","retry_wait")
    private val stopped = setOf("paused","blocked","limited")
    private val keys = listOf("id","pin","host","port","peer","remoteOnly")
    private val receipt = Regex("[0-7][0-9A-HJKMNP-TV-Z]{25}")
    private fun now() = System.currentTimeMillis()/1000
    private fun folder(ctx: Context) = ctx.noBackupFilesDir.resolve("alerts")
    private fun read(ctx: Context) = JSONArray(AlertHistory.access(folder(ctx),null) ?: "[]")
    private fun write(ctx: Context, rows: JSONArray) {
        val dir = folder(ctx)
        check(dir.isDirectory || dir.mkdirs())
        AlertHistory.access(dir,rows.toString())
    }

    fun allowed(ctx: Context): Boolean {
        val manager = ctx.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel(CHANNEL,"Задания",NotificationManager.IMPORTANCE_DEFAULT))
        return manager.areNotificationsEnabled() && manager.getNotificationChannel(CHANNEL)?.importance != NotificationManager.IMPORTANCE_NONE
    }

    private fun secure(ctx: Context) = ctx.getSystemService(KeyguardManager::class.java).isDeviceSecure
    private fun JSONArray.rows() = (0 until length()).map { getJSONObject(it) }
    private fun same(a: JSONObject,b: JSONObject) =
        a.opt("receipt")==b.opt("receipt") && a.opt("reportId")==b.opt("reportId") && a.getLong("until")==b.getLong("until") &&
            keys.all { a.opt(it)==b.opt(it) }
    private fun valid(a: JSONObject, time: Long) = a.optLong("until") in (time+1)..(time+DAY)
    private fun live(a: JSONObject) = !a.optBoolean("finished") && valid(a,now())

    // Serialize only the selected route and receipt. The worker never reads
    // PhoneHistory, messages, answers, or a method supplied by the UI.
    internal fun snapshot(host: JSONObject, task: JSONObject, time: Long): JSONObject? {
        val row = JSONObject().put("until",task.optLong("watchUntil")).put("receipt",task.optString("receipt"))
        if (!valid(row,time) || !receipt.matches(row.getString("receipt"))) return null
        return route(row,host)
    }

    private fun route(row:JSONObject,host:JSONObject): JSONObject? {
        for (key in keys) if (!host.isNull(key)) row.put(key,host.get(key))
        if (!row.optString("pin").matches(Regex("[0-9a-f]{64}")) ||
            !row.optString("id").matches(Regex("[0-9a-f]{32}")) ||
            row.optString("host").isBlank() || row.optInt("port") !in 1..65535) return null
        return row
    }

    private val marker = Regex("[0-9a-f]{24}")
    private fun markers(array: JSONArray): Set<String> {
        require(array.length() <= 1024)
        return (0 until array.length()).map {
            val value = array.get(it) as String
            require(marker.matches(value))
            value
        }.toSet().also { require(it.size == array.length()) }
    }

    private fun subscription(host: JSONObject,time: Long): JSONObject? {
        val watch = host.optJSONObject("reportWatch") ?: return null
        val row = JSONObject().put("until",watch.optLong("watchUntil")).put("reportId",watch.optString("id"))
        if (!valid(row,time) || !row.getString("reportId").matches(Regex("[a-f0-9]{32}"))) return null
        row.put("seen",JSONArray(markers(watch.getJSONArray("markers"))))
        return route(row,host)
    }

    internal fun method(row: JSONObject) = if (row.has("reportId")) "sessions" else "query"

    private fun observeReports(row:JSONObject,reply:JSONObject):String? {
        require(reply.length()==1)
        if (reply.opt("enabled")==false || reply.opt("error")=="denied") {
            row.put("finished",true)
            return null
        }
        val fresh = markers(reply.getJSONArray("markers"))
        val seen = markers(row.getJSONArray("seen"))
        row.put("seen",JSONArray(fresh))
        return "report".takeIf {fresh.any {it !in seen}}
    }

    @Synchronized fun sync(ctx: Context, history: String) {
        if (!folder(ctx).exists() && !history.contains("\"watchUntil\"")) return
        val scheduler = ctx.getSystemService(JobScheduler::class.java)
        try {
            val previous = read(ctx).rows()
            val before = JSONArray(previous).toString()
            val next = JSONArray()
            val time = now()
            for (host in JSONArray(history).rows()) {
                subscription(host,time)?.let { candidate ->
                    next.put(previous.find {same(it,candidate)} ?: candidate)
                }
                for (task in host.getJSONArray("tasks").rows()) {
                    val candidate = snapshot(host,task,time) ?: continue
                    val old = previous.find { same(it,candidate) }
                    val status = task.optString("status")
                    if (status in active || status in stopped) {
                        if (old!=null && live(old) && status in stopped && old.optString("last")!=status &&
                            !task.optBoolean("status_unconfirmed")) {
                            notify(ctx,status)
                            old.put("last",status)
                        }
                        next.put(old ?: candidate.put("last",status))
                    } else if (old!=null && live(old) && status in setOf("completed","cancelled")) {
                        notify(ctx,status)
                    }
                }
            }
            if (next.toString()!=before) write(ctx,next)
            if (next.rows().none { live(it) }) {
                scheduler.cancel(JOB)
            } else if (scheduler.getPendingJob(JOB)==null) {
                val job = JobInfo.Builder(JOB,ComponentName(ctx,TaskAlertJob::class.java))
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setPeriodic(15*60*1000L).build()
                check(scheduler.schedule(job)==JobScheduler.RESULT_SUCCESS)
            }
        } catch (e: Exception) {
            scheduler.cancel(JOB)
            throw e
        }
    }

    internal fun arguments(row: JSONObject): Map<String,Any> {
        val args = keys.filterNot {row.isNull(it)}.associateWith {row.get(it)}.toMutableMap()
        args["body"] = if (row.has("reportId")) """{"op":"report_status"}""" else JSONObject().put("receipt",row.getString("receipt")).put("action","status").toString()
        return args
    }

    internal fun observe(row: JSONObject, reply: JSONObject, time: Long): String? {
        require(valid(row,time) && !row.optBoolean("finished"))
        if (row.has("reportId")) return observeReports(row,reply)
        require(reply.getString("receipt")==row.getString("receipt") && reply.isNull("page") && reply.has("status"))
        val status = if (reply.isNull("status")) "pending" else reply.getString("status")
        val steps = reply.get("iterations")
        val tokens = reply.get("tokens")
        require((steps is Int || steps is Long) && (tokens is Int || tokens is Long))
        require(reply.getLong("iterations")>=0 && reply.getLong("tokens")>=0)
        val old = row.optString("last")
        val event = when (status) {
            "completed","cancelled" -> {
                row.put("finished",true)
                status
            }
            in stopped -> status.takeIf {old!=status}
            in active -> {
                val progress = "$status/$steps/$tokens"
                if (progress!=row.optString("progress") || old!=status) {
                    row.put("since",time).put("progress",progress).remove("warned")
                    null
                } else if (status=="running" && !row.optBoolean("warned") && time-row.getLong("since")>=1800) {
                    row.put("warned",true)
                    "unchanged"
                } else null
            }
            else -> throw IllegalArgumentException()
        }
        row.put("last",status)
        return event
    }

    @Synchronized fun pending(ctx: Context) = read(ctx).rows().filter {live(it)}
    @Synchronized fun authorize(ctx: Context, row: JSONObject) {
        check(secure(ctx) && allowed(ctx) && pending(ctx).any {same(it,row)})
    }

    @Synchronized fun accept(ctx: Context,row: JSONObject,reply: JSONObject) {
        authorize(ctx,row)
        val rows=read(ctx)
        val stored=rows.rows().first {same(it,row)}
        val event=observe(stored,reply,now())
        write(ctx,rows)
        if (event!=null) notify(ctx,event)
    }

    internal fun notify(ctx: Context,event: String) {
        if (!secure(ctx) || !allowed(ctx)) return
        val message = when(event) {
            "report" -> "Готов отчёт по расписанию"
            "completed" -> "Задание завершено"
            "cancelled" -> "Задание отменено"
            "unchanged" -> "За 30 минут не видно изменений счётчиков задания"
            else -> "Задание требует внимания"
        }
        val intent=PendingIntent.getActivity(ctx,0,Intent(ctx,MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),PendingIntent.FLAG_IMMUTABLE)
        val notification=Notification.Builder(ctx,CHANNEL)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("Rook").setContentText(message)
            .setContentIntent(intent).setAutoCancel(true)
            .setVisibility(Notification.VISIBILITY_SECRET).setLocalOnly(true).build()
        ctx.getSystemService(NotificationManager::class.java).notify(event,JOB,notification)
    }

    @Synchronized fun cleanup(ctx: Context) {
        val rows=read(ctx).rows()
        val keep=rows.filter { valid(it,now()) }
        if (keep.size!=rows.size) write(ctx,JSONArray(keep))
        if (keep.none {live(it)}) ctx.getSystemService(JobScheduler::class.java).cancel(JOB)
    }
}

class TaskAlertJob : JobService() {
    private val executor=Executors.newSingleThreadExecutor()
    private var running=AtomicBoolean(false)
    override fun onStartJob(params: JobParameters): Boolean {
        val active=AtomicBoolean(true)
        running=active
        executor.execute {
            try {
                for (row in TaskAlerts.pending(this)) {
                    if (!active.get()) break
                    try {
                        val response=Controller.request(TaskAlerts.method(row),TaskAlerts.arguments(row),applicationContext) {
                            check(active.get())
                            TaskAlerts.authorize(this,row)
                        }
                        if (active.get()) TaskAlerts.accept(this,row,JSONObject(response))
                    } catch (_:Exception) {
                        // Connectivity and permission failures never imply a task event.
                    }
                }
                TaskAlerts.cleanup(this)
            } catch (_:Exception) {
                // Storage may be unavailable while the device is locked.
            } finally {
                mainExecutor.execute {if (active.getAndSet(false)) jobFinished(params,false)}
            }
        }
        return true
    }
    override fun onStopJob(params: JobParameters): Boolean {
        running.set(false)
        return false
    }
    override fun onDestroy() {
        running.set(false)
        executor.shutdownNow()
        super.onDestroy()
    }
}
