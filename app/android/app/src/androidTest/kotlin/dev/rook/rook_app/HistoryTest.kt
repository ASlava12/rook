package dev.rook.rook_app

import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import java.nio.file.Files
import javax.crypto.AEADBadTagException

class HistoryTest {
    @Test fun encryptedHistoryRoundTripAndTamperDetection() {
        val ctx = InstrumentationRegistry.getInstrumentation().targetContext
        val folder = Files.createTempDirectory(ctx.cacheDir.toPath(), "history").toFile()
        val file = folder.resolve("hosts.v1")
        val data = """[{"text":"private-test-message-4221"}]"""
        try {
            assertNull(PhoneHistory.access(folder, null))
            PhoneHistory.access(folder, data)
            val first = file.readBytes()
            assertFalse(first.decodeToString().contains("private-test-message-4221"))
            assertEquals(data, PhoneHistory.access(folder, null))
            PhoneHistory.access(folder, data)
            val second = file.readBytes()
            assertFalse(first.contentEquals(second))
            second[second.lastIndex] = (second.last().toInt() xor 1).toByte()
            file.writeBytes(second)
            assertThrows(AEADBadTagException::class.java) { PhoneHistory.access(folder, null) }
            assertArrayEquals(second, file.readBytes())
        } finally {
            file.delete()
            folder.delete()
        }
    }
}
