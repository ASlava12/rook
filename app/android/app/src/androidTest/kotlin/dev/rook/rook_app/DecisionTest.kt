package dev.rook.rook_app

import org.junit.Assert.*
import org.junit.Test

class DecisionTest {
    private val request = mapOf("id" to "registration", "pin" to "certificate",
        "body" to """{"op":"decide","session":"s","epoch":"e","id":"i","ticket":"t","allow_once":true}""")

    @Test fun bothChoicesRequireAuthentication() {
        assertTrue(DecisionPermit.decision(request))
        assertTrue(DecisionPermit.decision(request + ("body" to request.getValue("body").replace("true","false"))))
        assertFalse(DecisionPermit.decision(mapOf("body" to """{"op":"review"}""")))
        assertTrue(runCatching { DecisionPermit.decision(mapOf("body" to """{"op":"decide"}""")) }.isFailure)
    }

    @Test fun bindingLifetimeAndReplay() {
        var time = 0L
        val permit = DecisionPermit { time }
        assertNull(permit.consume(request))
        permit.issue(request)
        time += 29999
        val stillValid = requireNotNull(permit.consume(request.toMap()))
        assertTrue(stillValid())
        time++
        assertFalse(stillValid())
        assertNull(permit.consume(request))
        for (field in request.keys) {
            permit.issue(request)
            assertNull(permit.consume(request + (field to "other")))
            assertNull(permit.consume(request))
        }
        permit.issue(request)
        time += 30000
        assertNull(permit.consume(request))
        permit.issue(request)
        permit.clear()
        assertNull(permit.consume(request))
    }
}

// Opt-in interactive test. Enter the test device credential in the system
// prompt. The test only checks local state and never contacts a controller.
class CredentialPromptTest {
    @Test fun confirmOnce() {
        val registry = androidx.test.platform.app.InstrumentationRegistry.getInstrumentation()
        org.junit.Assume.assumeTrue(androidx.test.platform.app.InstrumentationRegistry.getArguments()
            .getString("fixture") == "rook-credential")
        val activity = registry.startActivitySync(android.content.Intent(registry.targetContext,
            MainActivity::class.java).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK))
        val answer = java.util.concurrent.CompletableFuture<Boolean>()
        val request = mapOf("body" to """{"op":"decide","session":"s","epoch":"e","id":"a","ticket":"t","allow_once":true}""")
        try {
            registry.waitForIdleSync()
            registry.runOnMainSync {
                val access = OwnerAccess(activity)
                access.authenticate(object : io.flutter.plugin.common.MethodChannel.Result {
                    override fun success(result: Any?) {
                        answer.complete(result == true && access.current() != null &&
                            access.permit.consume(request)?.invoke() == true && access.permit.consume(request) == null)
                    }
                    override fun error(code: String, message: String?, details: Any?) {
                        answer.completeExceptionally(IllegalStateException(code))
                    }
                    override fun notImplemented() { answer.complete(false) }
                }, request)
            }
            assertTrue(answer.get(90, java.util.concurrent.TimeUnit.SECONDS))
        } finally {
            registry.runOnMainSync { activity.finish() }
        }
    }
}
