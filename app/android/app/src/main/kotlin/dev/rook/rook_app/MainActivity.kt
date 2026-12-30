package dev.rook.rook_app

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.security.*
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.Executors
import javax.net.ssl.*
import javax.security.auth.x500.X500Principal

@androidx.annotation.Keep
private object RookNetwork {
    init { System.loadLibrary("rook_bridge") }
    external fun open(peer: String, app: android.content.Context): Int
    external fun route(port: Int): Int
}

// Dashboard probes can wait on several unreachable peers at once. Keep
// interactive calls, including a stop request, independent of those waits.
internal class ControllerWorkers : AutoCloseable {
    private val interactive = Executors.newFixedThreadPool(3)
    private val overview = Executors.newFixedThreadPool(3)

    fun execute(method: String, background: Boolean, action: Runnable) {
        val executor = if (background && method == "sessions") overview else interactive
        executor.execute(action)
    }

    override fun close() {
        overview.shutdownNow()
        interactive.shutdownNow()
    }
}

private class InterruptedTransfer(cause: java.io.IOException) : java.io.IOException(cause)

class MainActivity : FlutterActivity() {
    private val owner by lazy { OwnerAccess(this) }
    private val inboxPicker by lazy { InboxPicker(this,owner) }
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: android.content.Intent?) {
        if (!inboxPicker.accept(requestCode,resultCode,data)) super.onActivityResult(requestCode,resultCode,data)
    }
    private val history = Executors.newSingleThreadExecutor()
    private lateinit var channel: MethodChannel
    override fun onCreate(savedInstanceState: android.os.Bundle?) {
        window.addFlags(android.view.WindowManager.LayoutParams.FLAG_SECURE)
        super.onCreate(savedInstanceState)
    }
    // Hide the navigator before Android can switch tasks. onStop alone can be
    // skipped on a quick return or delayed by a transition.
    override fun onPause() {
        owner.lock()
        if (::channel.isInitialized) channel.invokeMethod("locked", null)
        super.onPause()
    }
    override fun onStop() {
        owner.lock()
        if (::channel.isInitialized) channel.invokeMethod("locked", null)
        super.onStop()
    }

    private val workers = ControllerWorkers()
    override fun configureFlutterEngine(engine: FlutterEngine) {
        super.configureFlutterEngine(engine)
        channel = MethodChannel(engine.dartExecutor.binaryMessenger,"rook/controller")
        channel.setMethodCallHandler { call, result ->
            if (call.method == "unlock") {
                owner.authenticate(result)
                return@setMethodCallHandler
            }
            val grant = owner.current()
            if (grant == null) {
                result.error("locked","Откройте Rook для доступа.",null)
                return@setMethodCallHandler
            }
            if (call.method == "pickInboxFile") {
                inboxPicker.open(result)
                return@setMethodCallHandler
            }
            if (call.method == "isOpen") {
                inboxPicker.resumeIfUnlocked()
                result.success(true)
                return@setMethodCallHandler
            }
            if (call.method == "alertPermission" || call.method == "approvalPermission") {
                val allowed = if (call.method == "approvalPermission") ApprovalMonitor.allowed(this) else TaskAlerts.allowed(this)
                result.success(allowed)
                if (!allowed) {
                    if (android.os.Build.VERSION.SDK_INT >= 33 &&
                        checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED &&
                        !getPreferences(MODE_PRIVATE).getBoolean("askedAlerts",false)) {
                        getPreferences(MODE_PRIVATE).edit().putBoolean("askedAlerts",true).apply()
                        requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 801)
                    } else {
                        startActivity(android.content.Intent(android.provider.Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                            .putExtra(android.provider.Settings.EXTRA_APP_PACKAGE,packageName))
                    }
                }
                return@setMethodCallHandler
            }
            if (call.method == "historyRead" || call.method == "historyWrite") {
                history.execute {
                    try {
                        val data = if (call.method == "historyWrite") call.arguments as String else null
                        val value = PhoneHistory.access(noBackupFilesDir, data)
                        // A history write must not appear to fail after it has committed.
                        val alertsOk = runCatching {
                            TaskAlerts.sync(applicationContext, data ?: value ?: "[]")
                        }.isSuccess
                        runOnUiThread {
                            if (value != null && owner.current() !== grant) result.error("locked","Rook заблокирован.",null)
                            else if(data!=null) result.success(alertsOk) else result.success(value)
                        }
                    } catch (_: Exception) {
                        runOnUiThread { result.error("storage","Не удалось открыть или сохранить защищённую историю.",null) }
                    }
                }
                return@setMethodCallHandler
            }
            val args = call.arguments as? Map<*,*> ?: emptyMap<String,String>()
            if (call.method in setOf("watchApprovals","stopApprovals","watchingApprovals")) {
                try {
                    when (call.method) {
                        "watchApprovals" -> ApprovalMonitor.start(this,args)
                        "stopApprovals" -> ApprovalMonitor.stop(this,args)
                    }
                    result.success(ApprovalMonitor.watching(args))
                } catch (_:Exception) {
                    result.error("monitor","Проверка разрешений недоступна.",null)
                }
                return@setMethodCallHandler
            }
            var decisionValid: (() -> Boolean)? = null
            if (call.method == "authorizeDecision" || call.method == "sessions") {
                val decision = runCatching { DecisionPermit.decision(args) }.getOrNull()
                if (call.method == "authorizeDecision" && decision == true) {
                    owner.authenticate(result, args)
                    return@setMethodCallHandler
                }
                if (decision == true) decisionValid = owner.permit.consume(args)
                if (decision == null || call.method == "authorizeDecision" ||
                    (decision && decisionValid == null)) {
                    result.error("decision_auth","Повторите проверку действия.",null)
                    return@setMethodCallHandler
                }
            }
            workers.execute(call.method, args["overview"] == true) {
                val measure = args["measure"] == true
                var transport = "unknown"
                try {
                    val response = Controller.request(call.method,args,applicationContext, { transport = it }) {
                        check(owner.current() === grant && decisionValid?.invoke() != false)
                    }
                    runOnUiThread {
                        if (owner.current() !== grant) result.error("locked","Rook заблокирован.",null)
                        else if (measure) result.success(mapOf("body" to response, "transport" to transport))
                        else result.success(response)
                    }
                } catch (e: Exception) {
                    val msg = when(e) {
                        is SSLException, is CertificateException -> "Проверка сертификата не пройдена. Проверьте адрес и регистрацию."
                        is java.net.SocketTimeoutException -> "Время ожидания истекло. Проверьте сеть и подтверждение на ПК."
                        is java.net.ConnectException -> "Нет соединения. Проверьте адрес и порт Rook на ПК."
                        else -> "Нет ответа от Rook. Проверьте маршрут и доступ устройства."
                    }
                    runOnUiThread {
                        if (owner.current() !== grant) result.error("locked","Rook заблокирован.", null)
                        else result.error(if (e is InterruptedTransfer) "file_interrupted" else "connection",msg,if (measure) transport else null)
                    }
                }
            }
        }
    }
    override fun onDestroy() {
        owner.destroy()
        inboxPicker.destroy()
        history.shutdown()
        workers.close()
        super.onDestroy()
    }
}

internal object Controller {
    private const val alias = "rook.controller.v2"
    private fun digest(bytes: ByteArray) = MessageDigest.getInstance("SHA-256").digest(bytes)
    private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it) }
    @Synchronized private fun identity(): KeyStore.PrivateKeyEntry {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        if(!store.containsAlias(alias)) {
            val generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC,"AndroidKeyStore")
            generator.initialize(KeyGenParameterSpec.Builder(alias,KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_NONE,KeyProperties.DIGEST_SHA256,KeyProperties.DIGEST_SHA384,KeyProperties.DIGEST_SHA512)
                .setCertificateSubject(X500Principal("CN=Rook Android")).build())
            generator.generateKeyPair()
        }
        return store.getEntry(alias,null) as KeyStore.PrivateKeyEntry
    }
    // One TLS connection, at most 24 ordinary file frames. Do not accept
    // arbitrary session operations here: decisions require a separate permit.
    private fun fileBatch(body:String, send:(ByteArray)->String):String {
        require(body.length <= 160000)
        val file = org.json.JSONObject(body)
        require(file.getString("op") == "file")
        val hash = file.getString("sha256")
        require(hash.matches(Regex("[a-f0-9]{64}")))
        val size = file.getInt("size")
        val start = file.getInt("offset")
        val block = 4608
        val page = block * 24
        val data = android.util.Base64.decode(file.getString("data"),android.util.Base64.DEFAULT)
        require(size in 1..8388608 && start in 0 until size)
        require(data.size in 1..minOf(size-start,page-start%page))
        var sent = 0
        while (true) {
            val n = minOf(block,data.size-sent)
            val chunk = android.util.Base64.encodeToString(data,sent,n,android.util.Base64.NO_WRAP)
            val offset = start + sent
            // All interpolated fields have a restricted numeric, hex or base64 alphabet.
            val payload = """{"op":"file","sha256":"$hash","size":$size,"offset":$offset,"data":"$chunk"}"""
            val response = send(payload.toByteArray())
            sent += n
            if (sent == data.size) return response
            val ack = org.json.JSONObject(response)
            if (ack.has("error") || ack.optBoolean("complete") ||
                ack.optInt("offset",-1) != start+sent) return response
        }
    }

    fun request(method:String,args:Map<*,*>,app:android.content.Context, observe: (String) -> Unit = {}, authorize: () -> Unit): String {
        authorize()
        val entry=identity()
        val cert=entry.certificate as X509Certificate
        if(method=="pin")return hex(digest(cert.encoded))
        val pair=method=="pair"
        val expected=args["pin"] as String
        val host=args["host"] as String
        val port=args["port"] as Int
        val peer=if(pair)null else args["peer"] as? String
        val internet=peer!=null
        if(internet) require(peer!!.length<=340 && peer.substringBefore('@').matches(Regex("[a-f0-9]{64}")))
        val protocols = if (pair) arrayOf("rook-pair/2", "rook-pair/1") else arrayOf("rook-registered/1")
        val keys=object: X509ExtendedKeyManager() {
            override fun getClientAliases(t:String?,issuers:Array<out Principal>?)=arrayOf(alias)
            override fun chooseClientAlias(t:Array<out String>?,issuers:Array<out Principal>?,s:Socket?)=alias
            override fun chooseEngineClientAlias(t:Array<out String>?,issuers:Array<out Principal>?,engine:SSLEngine?)=alias
            override fun getServerAliases(t:String?,issuers:Array<out Principal>?):Array<String>?=null
            override fun chooseServerAlias(t:String?,issuers:Array<out Principal>?,s:Socket?):String?=null
            override fun getCertificateChain(a:String?)=arrayOf(cert)
            override fun getPrivateKey(a:String?)=entry.privateKey
        }
        val trust=object: X509TrustManager {
            override fun getAcceptedIssuers()=emptyArray<X509Certificate>()
            override fun checkClientTrusted(chain:Array<out X509Certificate>?,type:String?) {throw CertificateException()}
            override fun checkServerTrusted(chain:Array<out X509Certificate>?,type:String?) {
                val leaf=chain?.singleOrNull() ?: throw CertificateException()
                if(hex(digest(leaf.encoded))!=expected)throw CertificateException()
                leaf.checkValidity()
            }
        }
        val ctx=SSLContext.getInstance("TLSv1.3")
        ctx.init(arrayOf(keys),arrayOf(trust),null)
        var tunnelPort = 0
        fun connect():Socket {
            if(args["remoteOnly"]!=true || !internet) {
                val local=Socket()
                try {
                    local.connect(InetSocketAddress(host,port),if(internet)1100 else 8000)
                    observe("lan")
                    return local
                } catch(e: java.io.IOException) {
                    local.close()
                    if(!internet)throw e
                }
            }
            val tunnel=try { RookNetwork.open(requireNotNull(peer),app) } catch(e: LinkageError) {
                throw java.net.ConnectException("Missing bridge")
            }
            if(tunnel !in 1..65535)throw java.net.ConnectException("Offline")
            tunnelPort = tunnel
            observe("p2p")
            return Socket("127.0.0.1",tunnel)
        }
        connect().use { raw ->
            raw.soTimeout=10000
            authorize()
            if(pair){
                DataOutputStream(raw.getOutputStream()).apply { writeShort(cert.encoded.size);write(cert.encoded);flush() }
                val input=DataInputStream(raw.getInputStream())
                val length=input.readUnsignedShort()
                require(length in 1..4096)
                val der=ByteArray(length)
                input.readFully(der)
                if(hex(digest(der))!=expected)throw CertificateException()
            }
            (ctx.socketFactory.createSocket(raw,"controller.rook.invalid",port,true) as SSLSocket).use { tls ->
                tls.enabledProtocols=arrayOf("TLSv1.3")
                tls.sslParameters=tls.sslParameters.apply { applicationProtocols=protocols }
                tls.startHandshake()
                require(tls.applicationProtocol in protocols)
                val input=DataInputStream(tls.inputStream)
                val output=DataOutputStream(tls.outputStream)
                if(pair){
                    tls.soTimeout=120000
                    authorize()
                    output.write((args["invite"] as String).toByteArray())
                    output.flush()
                    val registration = ByteArray(16).also { input.readFully(it) }
                    authorize()
                    if (tls.applicationProtocol == "rook-pair/2") {
                        output.write(registration)
                        output.flush()
                    }
                    return hex(registration)
                }
                val id=args["id"] as String
                require(id.matches(Regex("[a-f0-9]{32}")))
                authorize()
                output.write(id.chunked(2).map{it.toInt(16).toByte()}.toByteArray())
                output.writeByte(1)
                output.flush()
                require(input.readUnsignedByte()==2)
                if(method=="probe")return "{}"
                fun frame(command:Int, payload:ByteArray):String {
                    require(payload.size <= when(command) {3 -> 65536; 6 -> 8192; else -> 512})
                    authorize()
                    output.writeByte(command)
                    output.writeInt(payload.size)
                    output.write(payload)
                    output.flush()
                    val size=input.readInt()
                    require(size in 1..(if(command==3)256 else 32768))
                    return String(ByteArray(size).also{input.readFully(it)},Charsets.UTF_8)
                }
                val body=args["body"] as String
                val response = when(method) {
                    "submit" -> frame(3,body.toByteArray())
                    "query" -> frame(4,body.toByteArray())
                    "sessions" -> frame(6,body.toByteArray())
                    "fileBatch" -> fileBatch(body) {
                        // Only the data exchange on an authenticated registration is resumable.
                        try { frame(6,it) }
                        catch (e: java.io.IOException) { throw InterruptedTransfer(e) }
                    }
                    else -> error("unknown operation")
                }
                if (tunnelPort != 0) {
                    // Same worker as open(). Sample before closing the live tunnel.
                    val route = try { RookNetwork.route(tunnelPort) } catch (_: LinkageError) { 0 }
                    observe(when (route) { 1 -> "direct"; 2 -> "relay"; else -> "p2p" })
                }
                return response
            }
        }
    }
}
