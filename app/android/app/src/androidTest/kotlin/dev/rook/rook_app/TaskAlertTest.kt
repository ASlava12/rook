package dev.rook.rook_app

import android.app.Notification
import android.app.NotificationManager
import android.app.job.JobScheduler
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test

class TaskAlertTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val now = System.currentTimeMillis()/1000
    private val receipt = "0".repeat(26)
    private val task = JSONObject().put("receipt",receipt).put("watchUntil",now+86400)
        .put("status","running").put("text","private-sentinel")
    private val host = JSONObject().put("pin","a".repeat(64)).put("id","b".repeat(32))
        .put("host","127.0.0.1").put("port",9).put("name","private-computer")
        .put("tasks",org.json.JSONArray().put(task))
    private fun reply(status:String)=JSONObject().put("receipt",receipt).put("status",status)
        .put("tokens",3).put("iterations",1)

    @Test fun onlyConfirmedChangesAndBoundedStatusQueries() {
        val row=TaskAlerts.snapshot(host,task,now)!!
        assertFalse(row.toString().contains("private"))
        assertNull(TaskAlerts.snapshot(host,JSONObject(task.toString()).put("watchUntil",now),now))
        assertNull(TaskAlerts.snapshot(host,JSONObject(task.toString()).removeWatch(),now))
        val args=TaskAlerts.arguments(row)
        val body=JSONObject(args["body"] as String)
        assertEquals(2,body.length())
        assertEquals("status",body.getString("action"))
        assertEquals(receipt,body.getString("receipt"))
        val before=row.toString()
        for (invalid in listOf(reply("completed").put("receipt","other"),reply("bogus"),
            reply("completed").put("iterations",-1),reply("completed").put("page","private"))) {
            assertThrows(IllegalArgumentException::class.java){TaskAlerts.observe(row,invalid,now)}
            assertEquals(before,row.toString())
        }
        assertNull(TaskAlerts.observe(row,reply("running"),now))
        assertNull(TaskAlerts.observe(row,reply("running"),now+1799))
        assertEquals("unchanged",TaskAlerts.observe(row,reply("running"),now+1800))
        assertNull(TaskAlerts.observe(row,reply("running"),now+1801))
        assertNull(TaskAlerts.observe(row,reply("running").put("tokens",4),now+3601))
        assertEquals("blocked",TaskAlerts.observe(row,reply("blocked"),now+3602))
        assertNull(TaskAlerts.observe(row,reply("blocked"),now+3603))
        assertEquals("completed",TaskAlerts.observe(row,reply("completed"),now+3700))
        assertThrows(IllegalArgumentException::class.java){TaskAlerts.observe(row,reply("completed"),now+3701)}
    }
    private fun JSONObject.removeWatch()=apply {remove("watchUntil")}

    @Test fun reportAlertsDeduplicateAndRespectCancellation() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("fixture")=="rook-alerts")
        val manager=app.getSystemService(NotificationManager::class.java)
        val a="a".repeat(24)
        val b="b".repeat(24)
        fun status(vararg ids:String)=JSONObject().put("markers",org.json.JSONArray(ids.toList()))
        host.put("tasks",org.json.JSONArray()).put("reportWatch",
            status(a).put("id","c".repeat(32)).put("watchUntil",now+86400))
        try {
            manager.cancel("report",801)
            TaskAlerts.sync(app,"[$host]")
            val row=TaskAlerts.pending(app).single()
            assertEquals("sessions",TaskAlerts.method(row))
            assertEquals("""{"op":"report_status"}""",TaskAlerts.arguments(row)["body"])
            assertFalse(row.toString().contains("private"))
            TaskAlerts.accept(app,row,status(a))
            assertFalse(manager.activeNotifications.any {it.tag=="report"})
            assertThrows(IllegalArgumentException::class.java){TaskAlerts.accept(app,row,status(b).put("reply","private"))}
            TaskAlerts.accept(app,row,status(a,b))
            val alert=manager.activeNotifications.first {it.tag=="report"}.notification
            assertEquals(Notification.VISIBILITY_SECRET,alert.visibility)
            assertEquals("Готов отчёт по расписанию",alert.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
            assertTrue(alert.actions.isNullOrEmpty())
            assertTrue(alert.flags and Notification.FLAG_LOCAL_ONLY != 0)
            manager.cancel("report",801)
            TaskAlerts.sync(app,"[$host]")
            TaskAlerts.accept(app,row,status(b,a))
            TaskAlerts.accept(app,row,status(b))
            assertFalse(manager.activeNotifications.any {it.tag=="report"})
            TaskAlerts.accept(app,row,JSONObject().put("enabled",false))
            TaskAlerts.sync(app,"[$host]")
            assertTrue(TaskAlerts.pending(app).isEmpty())
            TaskAlerts.sync(app,"[]")
            assertThrows(IllegalStateException::class.java){TaskAlerts.accept(app,row,status(a))}
        } finally {
            TaskAlerts.sync(app,"[]")
            manager.cancel("report",801)
        }
    }

    @Test fun isolatedEmulatorScheduleCancelAndNotification() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("fixture")=="rook-alerts")
        val scheduler=app.getSystemService(JobScheduler::class.java)
        val manager=app.getSystemService(NotificationManager::class.java)
        assertTrue(TaskAlerts.allowed(app))
        val history="[$host]"
        try {
            TaskAlerts.sync(app,history)
            assertNotNull(scheduler.getPendingJob(801))
            val row=TaskAlerts.pending(app).single()
            assertFalse(app.noBackupFilesDir.resolve("alerts/hosts.v1").readBytes().decodeToString().contains(receipt))
            TaskAlerts.sync(app,"[]")
            assertNull(scheduler.getPendingJob(801))
            assertThrows(IllegalStateException::class.java){TaskAlerts.accept(app,row,reply("completed"))}
            TaskAlerts.sync(app,history)
            TaskAlerts.accept(app,row,reply("completed"))
            assertTrue(TaskAlerts.pending(app).isEmpty())
            TaskAlerts.sync(app,history)
            assertTrue(TaskAlerts.pending(app).isEmpty())
            val alert=manager.activeNotifications.first {it.tag=="completed"}.notification
            assertEquals(Notification.VISIBILITY_SECRET,alert.visibility)
            assertEquals("Задание завершено",alert.extras.getCharSequence(Notification.EXTRA_TEXT).toString())
            assertTrue(alert.actions.isNullOrEmpty())
            assertTrue(alert.flags and Notification.FLAG_LOCAL_ONLY != 0)
        } finally {
            TaskAlerts.sync(app,"[]")
            manager.cancel("completed",801)
        }
    }
}
