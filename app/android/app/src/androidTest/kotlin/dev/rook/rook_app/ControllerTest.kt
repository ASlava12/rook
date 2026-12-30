package dev.rook.rook_app

import android.os.Bundle
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Only invoked against the disposable host in check_android.py. */
class ControllerTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val args = InstrumentationRegistry.getArguments()

    @Test fun boundedDocument() {
        val max = InboxPicker.LIMIT
        val source = ByteArray(max+9) { 42 }
        val unknown = source.inputStream()
        assertThrows(InboxPicker.TooLarge::class.java) { InboxPicker.bounded(unknown) {} }
        assertEquals(8,unknown.available())
        assertEquals(max,InboxPicker.bounded(source.inputStream(0,max)){}.size)
        var calls = 0
        assertThrows(IllegalStateException::class.java) {
            InboxPicker.bounded(source.inputStream()) { check(++calls < 2) }
        }
    }

    /** Dedicated disposable emulator only. Seed a real pairing into an empty profile. */
    @Test fun pickerProfile() {
        assumeTrue(args.getString("fixture")=="rook" && args.getString("emulator")=="yes")
        check(PhoneHistory.access(app.noBackupFilesDir,null)==null)
        val route=JSONObject().put("host","10.0.2.2").put("port",args.getString("controllerPort")!!.toInt())
            .put("id",args.getString("registration")!!).put("pin",args.getString("hostPin")!!)
            .put("name","RookInboxPC").put("tasks",org.json.JSONArray())
        args.getString("directPeer")?.let { route.put("peer",it) }
        PhoneHistory.access(app.noBackupFilesDir,"[$route]")
    }

    @Test fun inbox() {
        assumeTrue(args.getString("fixture")=="rook" && args.getString("emulator")=="yes")
        val id = args.getString("registration")!!
        val route = mapOf("host" to "10.0.2.2","port" to args.getString("controllerPort")!!.toInt(),
            "id" to id,"pin" to args.getString("hostPin")!!)
        val block=4608
        val page=block*24
        val limits=args.getString("stage")=="limits"
        val revoke=args.getString("stage")=="revoke"
        val content=if(limits || revoke) ByteArray(8*1024*1024) { -1 } else ByteArray(page*3+351) { (it%251).toByte() }
        val hash=java.security.MessageDigest.getInstance("SHA-256").digest(content).joinToString("") { "%02x".format(it) }
        fun call(method:String, body:String, slow:Boolean=false):JSONObject {
            return JSONObject(Controller.request(method,route+("body" to body),app) {
                if(slow) Thread.sleep(100)
            })
        }
        fun upload(start:Int, length:Int, batch:Boolean=true, slow:Boolean=false):JSONObject {
            val encoded=android.util.Base64.encodeToString(content,start,length,android.util.Base64.NO_WRAP)
            val body="""{"op":"file","sha256":"$hash","size":${content.size},"offset":$start,"data":"$encoded"}"""
            return call(if(batch && length>0) "fileBatch" else "sessions",body,slow)
        }
        val info=call("sessions","""{"op":"info"}""")
        assertTrue(info.getBoolean("files"))
        assertFalse(info.getBoolean("enabled"))
        if (revoke) {
            val encoded=android.util.Base64.encodeToString(content,1,65535,android.util.Base64.NO_WRAP)
            val body="""{"op":"file","sha256":"$hash","size":65536,"offset":1,"data":"$encoded"}"""
            try {
                call("fileBatch",body,true)
                fail("revoked controller should lose its active connection")
            } catch (_:java.io.IOException) { }
            return
        }
        val offset=upload(0,0).getInt("offset")
        if (limits) {
            assertEquals(0,offset)
            val begin=android.os.SystemClock.elapsedRealtime()
            for(start in content.indices step page) {
                val n=minOf(page,content.size-start)
                val response=upload(start,n)
                assertEquals("at $start: $response",start+n,response.optInt("offset",-1))
                if (start+n==content.size) {
                    assertTrue(response.getBoolean("complete"))
                    assertEquals(hash,response.getString("sha256"))
                }
            }
            val elapsed=android.os.SystemClock.elapsedRealtime()-begin
            InstrumentationRegistry.getInstrumentation().sendStatus(0,Bundle().apply{
                putString("fileLimitMs",elapsed.toString())
            })
            fun firstByte(size:Int) = call("sessions",
                """{"op":"file","sha256":"$hash","size":$size,"offset":0,"data":"/w=="}""")
            assertEquals("unavailable",firstByte(content.size+1).getString("error"))
            // Two completed transfers and six partial ones fill the inbox.
            for(size in listOf(2,3,4,5,6,65536)) assertEquals(1,firstByte(size).getInt("offset"))
            assertEquals("inbox_full",firstByte(8).getString("error"))
            assertEquals(content.size,upload(0,0).getInt("offset"))
            return
        }
        if(args.getString("stage")=="start") {
            assertEquals(0,offset)
            val start=android.os.SystemClock.elapsedRealtime()
            for (i in 0 until 24) {
                val result=upload(i*block,block,false)
                assertEquals("frame $i: $result",(i+1)*block,result.optInt("offset",-1))
            }
            val mid=android.os.SystemClock.elapsedRealtime()
            val result=upload(page,page)
            assertEquals("second page: $result",page*2,result.optInt("offset",-1))
            val end=android.os.SystemClock.elapsedRealtime()
            InstrumentationRegistry.getInstrumentation().sendStatus(0,Bundle().apply{
                putString("fileSample","${mid-start} ${end-mid}")
            })
            try {
                upload(2*page,page,true,true)
                fail("expected daemon interruption")
            } catch (_:java.io.IOException) { }
        } else {
            assertTrue("missing partial upload: $offset",offset in (2*page+1) until 3*page)
            assertEquals(3*page,upload(offset,3*page-offset).getInt("offset"))
            val receipt=upload(3*page,351)
            assertTrue(receipt.getBoolean("complete"))
            assertEquals(hash,receipt.getString("sha256"))
            assertEquals("$id-$hash-${content.size}",receipt.getString("folder"))
            assertEquals(content.size,upload(0,0).getInt("offset"))
            try {
                call("fileBatch","""{"op":"decide","allow_once":true}""")
                fail("file transport accepted a decision")
            } catch (_:IllegalArgumentException) { }
        }
    }

    @Test fun scheduledReport() {
        assumeTrue(args.getString("fixture")=="rook" && args.getString("emulator")=="yes")
        val route = mapOf("host" to "10.0.2.2","port" to args.getString("controllerPort")!!.toInt(),
            "id" to args.getString("registration")!!,"pin" to args.getString("hostPin")!!)
        fun fetch(op:String):JSONObject {
            val query=JSONObject().put("op",op)
            if(op=="report") query.put("session",args.getString("session"))
            return JSONObject(Controller.request("sessions",route+("body" to query.toString()),app){})
        }
        val host=JSONObject(route).put("tasks",org.json.JSONArray()).put("reportWatch",JSONObject()
            .put("id","d".repeat(32)).put("markers",org.json.JSONArray())
            .put("watchUntil",System.currentTimeMillis()/1000+86400))
        val manager=app.getSystemService(android.app.NotificationManager::class.java)
        manager.cancel("report",801)
        try {
            val deadline=android.os.SystemClock.elapsedRealtime()+45000
            while (fetch("report_status").getJSONArray("markers").length()==0) {
                assertTrue("missing scheduled report",android.os.SystemClock.elapsedRealtime()<deadline)
                Thread.sleep(500)
            }
            TaskAlerts.sync(app,"[$host]")
            val shell=InstrumentationRegistry.getInstrumentation().uiAutomation
            val fd=shell.executeShellCommand("cmd jobscheduler run -f ${app.packageName} 801")
            android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().use {it.readText()}
            val end=android.os.SystemClock.elapsedRealtime()+15000
            while (manager.activeNotifications.none {it.tag=="report"}) {
                assertTrue("no background report notification",android.os.SystemClock.elapsedRealtime()<end)
                Thread.sleep(200)
            }
            val item=fetch("reports").getJSONArray("items").getJSONObject(0)
            assertEquals(args.getString("session"),item.getString("session"))
            assertTrue(fetch("report").getString("reply").contains("ROOK_FIXTURE_RESULT"))
        } finally {
            TaskAlerts.sync(app,"[]")
            manager.cancel("report",801)
        }
    }

    @Test fun approvalAlert() {
        assumeTrue(args.getString("fixture")=="rook" && args.getString("emulator")=="yes")
        val route = mapOf("host" to "10.0.2.2","port" to args.getString("controllerPort")!!.toInt(),
            "id" to args.getString("registration")!!,"pin" to args.getString("hostPin")!!,
            "body" to "private-action", "text" to "hidden")
        assertEquals(setOf("id","host","port","pin"),ApprovalMonitor.route(route).keys)
        for (invalid in listOf("""{"seconds":1,"id":"leak"}""","""{"seconds":301}""","""{"seconds":"1"}""")) {
            assertTrue(runCatching { ApprovalMonitor.seconds(invalid) }.isFailure)
        }
        val test = InstrumentationRegistry.getInstrumentation()
        val activity = test.startActivitySync(android.content.Intent(app,MainActivity::class.java)
            .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK))
        val manager = app.getSystemService(android.app.NotificationManager::class.java)
        fun alert() = manager.activeNotifications.firstOrNull { it.id==ApprovalMonitor.ALERT }
        try {
            test.waitForIdleSync()
            test.runOnMainSync { ApprovalMonitor.start(activity,route) }
            test.runOnMainSync { activity.moveTaskToBack(true) }
            for (i in 0..100) {
                if (alert()!=null) break
                Thread.sleep(100)
            }
            val notice = requireNotNull(alert()).notification
            assertEquals(android.app.Notification.VISIBILITY_SECRET,notice.visibility)
            assertEquals("В чате ожидается решение",notice.extras.getString(android.app.Notification.EXTRA_TEXT))
            assertTrue(notice.actions.isNullOrEmpty())
            assertTrue(notice.timeoutAfter in 1..300000L)
            assertTrue(ApprovalMonitor.watching(route))
            assertFalse(ApprovalMonitor.watching(route+("id" to "different")))
        } finally {
            test.runOnMainSync { ApprovalMonitor.stop(activity,route);activity.finish() }
        }
        for (i in 0..30) {
            if (alert()==null) break
            Thread.sleep(100)
        }
        assertNull(alert())
    }

    @Test fun publicPin() {
        assumeTrue(args.getString("fixture") == "rook")
        val pin = Controller.request("pin", emptyMap<String, Any>(), app) {}
        InstrumentationRegistry.getInstrumentation().sendStatus(0, Bundle().apply {
            putString("phonePin", pin)
        })
    }

    @Test fun registeredLookup() {
        assumeTrue(args.getString("fixture") == "rook")
        val route = mutableMapOf<String, Any>(
            "host" to if (args.getString("emulator") == "yes") "10.0.2.2" else "127.0.0.1",
            "port" to args.getString("pairPort")!!.toInt(),
            "pin" to args.getString("hostPin")!!,
            "invite" to args.getString("invite")!!
        )
        var authorized = true
        var observed = ""
        fun call(method: String) = Controller.request(method, route, app, { observed = it }) { check(authorized) }
        val id = call("pair")
        assertTrue(id.matches(Regex("[a-f0-9]{32}")))
        route.remove("invite")
        route["id"] = id
        route["port"] = args.getString("controllerPort")!!.toInt()
        route["body"] = """{"op":"info"}"""
        val info = JSONObject(call("sessions"))
        assertTrue(info.getBoolean("tasks"))
        assertTrue(info.getBoolean("receipt_lookup"))
        val key = "ab".repeat(16)
        route["body"] = """{"request_id":"$key","expires_at":1}"""
        observed = ""
        val answer = JSONObject(call("query"))
        assertEquals("lan", observed)
        assertEquals(key, answer.getString("request_id"))
        assertEquals(1L, answer.getLong("expires_at"))
        assertTrue(answer.has("receipt") && answer.isNull("receipt"))
        if (args.getString("alerts")=="yes") {
            assertEquals("yes",args.getString("emulator"))
            assertTrue(TaskAlerts.allowed(app))
            val now=System.currentTimeMillis()/1000
            route["body"]=JSONObject().put("request_id","fe".repeat(16)).put("expires_at",now+90)
                .put("text","Read fixture.txt and return ROOK_FIXTURE_PROMPT result").toString()
            val ack=JSONObject(call("submit"))
            assertFalse(ack.getBoolean("duplicate"))
            val receipt=ack.getString("receipt")
            val job=JSONObject().put("receipt",receipt).put("watchUntil",now+86400).put("status","pending")
            val host=JSONObject(route).put("tasks",org.json.JSONArray().put(job))
            val manager=app.getSystemService(android.app.NotificationManager::class.java)
            manager.cancel("completed",801)
            try {
                TaskAlerts.sync(app,"[$host]")
                assertEquals(receipt,TaskAlerts.pending(app).single().getString("receipt"))
                // Wait for the isolated fixture, then let Android invoke JobService.
                route["body"]=JSONObject().put("receipt",receipt).put("action","status").toString()
                val deadline=android.os.SystemClock.elapsedRealtime()+30000
                while (JSONObject(call("query")).optString("status")!="completed") {
                    assertTrue("fixture timeout",android.os.SystemClock.elapsedRealtime()<deadline)
                    Thread.sleep(500)
                }
                authorized=false
                val shell=InstrumentationRegistry.getInstrumentation().uiAutomation
                val fd=shell.executeShellCommand("cmd jobscheduler run -f ${app.packageName} 801")
                val report=android.os.ParcelFileDescriptor.AutoCloseInputStream(fd).bufferedReader().use {it.readText()}
                val end=android.os.SystemClock.elapsedRealtime()+15000
                while (manager.activeNotifications.none {it.tag=="completed"}) {
                    assertTrue("no background notification: $report",android.os.SystemClock.elapsedRealtime()<end)
                    Thread.sleep(200)
                }
                assertTrue(TaskAlerts.pending(app).isEmpty())
            } finally {
                TaskAlerts.sync(app,"[]")
                manager.cancel("completed",801)
            }
        }
        args.getString("directPeer")?.let { peer ->
            assertEquals("yes", args.getString("emulator"))
            assertTrue(peer.matches(Regex("[0-9a-f]{64}@emulator:[0-9]{1,5}")))
            val host = route.getValue("host")
            // Reuse the same Android Keystore identity after each route change.
            for (direct in listOf(true, false, true)) {
                if (direct) {
                    route["peer"] = peer
                    route["remoteOnly"] = true
                    route["host"] = "127.0.0.1"
                } else {
                    route.remove("peer")
                    route.remove("remoteOnly")
                    route["host"] = host
                }
                val start = android.os.SystemClock.elapsedRealtime()
                observed = ""
                val result = JSONObject(call("query"))
                val elapsed = android.os.SystemClock.elapsedRealtime() - start
                assertEquals(if (direct) "direct" else "lan", observed)
                assertEquals(key, result.getString("request_id"))
                assertTrue(result.has("receipt") && result.isNull("receipt"))
                InstrumentationRegistry.getInstrumentation().sendStatus(0, Bundle().apply {
                    putString("routeSample", "$observed $elapsed")
                })
            }
            // A working transport must still reject the wrong host identity.
            route["pin"] = "0".repeat(64)
            assertThrows(javax.net.ssl.SSLException::class.java) { call("query") }
        }
        authorized = false
        assertThrows(IllegalStateException::class.java) { call("query") }
    }
}
