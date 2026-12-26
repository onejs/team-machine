package dev.teammachine.authentication

import dev.onejs.one.source.OneModule
import java.net.InetAddress
import java.net.ServerSocket
import java.net.URI
import java.net.URLDecoder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

object SignInReturn : OneModule {
    private var listener: ServerSocket? = null
    private var destination: URI? = null

    @Synchronized
    fun listen(redirect: String) {
        val uri = URI(redirect)
        require(uri.scheme == "http" && uri.host in setOf("localhost", "127.0.0.1"))
        require(uri.port in 1024..65535 && uri.userInfo == null && listener == null)
        listener = ServerSocket(uri.port, 4, InetAddress.getByName("127.0.0.1")).apply { soTimeout = 300000 }
        destination = uri
    }

    @Synchronized
    fun close() {
        listener?.close()
        listener = null
        destination = null
    }

    suspend fun receive(state: String): String = withContext(Dispatchers.IO) {
        val (server, expected) = synchronized(this@SignInReturn) {
            Pair(checkNotNull(listener), checkNotNull(destination))
        }
        while (!server.isClosed) {
            val query = server.accept().use { socket ->
                socket.soTimeout = 5000
                val reader = socket.getInputStream().bufferedReader(Charsets.US_ASCII)
                val line = reader.readLine()?.split(' ') ?: return@use null
                if (line.size != 3 || line[0] != "GET") return@use null
                val target = runCatching { URI(line[1]) }.getOrNull() ?: return@use null
                if (target.rawPath != expected.rawPath || target.rawAuthority != null || target.isAbsolute) return@use null
                val query = target.rawQuery ?: return@use null
                val states = query.split('&').filter { it.startsWith("state=") }
                if (states.size != 1 || URLDecoder.decode(states.first().drop(6), "UTF-8") != state) return@use null
                var validHost = false
                while (true) {
                    val header = reader.readLine() ?: return@use null
                    if (header.isEmpty()) break
                    if (header.equals("Host: " + expected.rawAuthority, ignoreCase = true)) validHost = true
                }
                if (!validHost) return@use null
                socket.getOutputStream().write(("HTTP/1.1 200 OK\r\nCache-Control: no-store\r\n" +
                    "Referrer-Policy: no-referrer\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n" +
                    "Return to Team Machine to finish signing in.").toByteArray())
                query
            }
            if (query != null) return@withContext query
        }
        ""
    }
}
