package dev.rook.rook_app

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerWorkersTest {
    @Test fun stalledDashboardDoesNotDelayInteractiveCalls() {
        val workers = ControllerWorkers()
        val occupied = CountDownLatch(3)
        val release = CountDownLatch(1)
        val done = CountDownLatch(3)
        try {
            repeat(3) {
                workers.execute("sessions", true) {
                    occupied.countDown()
                    release.await(15, TimeUnit.SECONDS)
                    done.countDown()
                }
            }
            assertTrue(occupied.await(5, TimeUnit.SECONDS))
            val interactive = CountDownLatch(3)
            for (method in listOf("sessions", "query", "submit")) {
                workers.execute(method, false) { interactive.countDown() }
            }
            assertTrue(interactive.await(3, TimeUnit.SECONDS))
        } finally {
            release.countDown()
            done.await(5, TimeUnit.SECONDS)
            workers.close()
        }
    }
}
