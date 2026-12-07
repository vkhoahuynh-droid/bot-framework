package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.util.Collections

/** A minimal HTTP/1.1 server on a local port (one request per connection). */
private class MiniHttp(private val handle: (Req) -> Resp) : AutoCloseable {
    class Req(val method: String, val path: String, val query: String?, val headers: Map<String, String>, val body: ByteArray)
    class Resp(val status: Int, val body: ByteArray = ByteArray(0), val headers: Map<String, String> = emptyMap())

    private val server = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))
    val base = "http://127.0.0.1:${server.localPort}"

    init {
        Thread {
            while (!server.isClosed) {
                val s = runCatching { server.accept() }.getOrNull() ?: break
                runCatching {
                    s.use { sock ->
                        val input = sock.getInputStream()
                        val head = readHead(input)
                        val lines = head.split("\r\n")
                        val (method, target) = lines[0].split(" ").let { it[0] to it[1] }
                        val headers = lines.drop(1).filter { it.contains(':') }
                            .associate { it.substringBefore(':').trim().lowercase() to it.substringAfter(':').trim() }
                        val len = headers["content-length"]?.toInt() ?: 0
                        val body = ByteArray(len)
                        var off = 0
                        while (off < len) {
                            val n = input.read(body, off, len - off)
                            if (n < 0) break
                            off += n
                        }
                        val r = handle(Req(method, target.substringBefore('?'), target.substringAfter('?', "").ifEmpty { null }, headers, body))
                        val out = sock.getOutputStream()
                        val sb = StringBuilder("HTTP/1.1 ${r.status} X\r\nConnection: close\r\nContent-Length: ${r.body.size}\r\n")
                        r.headers.forEach { (k, v) -> sb.append("$k: $v\r\n") }
                        sb.append("\r\n")
                        out.write(sb.toString().toByteArray())
                        out.write(r.body)
                        out.flush()
                    }
                }
            }
        }.apply { isDaemon = true; start() }
    }

    private fun readHead(input: InputStream): String {
        val buf = ByteArrayOutputStream()
        var last4 = 0
        while (true) {
            val b = input.read()
            if (b < 0) break
            buf.write(b)
            last4 = (last4 shl 8) or b
            if (last4 == 0x0d0a0d0a) break
        }
        return buf.toString("ISO-8859-1")
    }

    override fun close() = server.close()
}

class GitHubClientTest {
    @Test
    fun listReposPagesWithTheTokenAndNeedsOne() {
        val seen = Collections.synchronizedList(mutableListOf<String>())
        MiniHttp { req ->
            seen += "${req.path}?${req.query} auth=${req.headers["authorization"]}"
            if (req.path != "/user/repos") MiniHttp.Resp(404) else {
                val page = req.query?.split('&')?.firstOrNull { it.startsWith("page=") }?.removePrefix("page=")?.toInt() ?: 1
                val count = if (page == 1) 100 else 1
                val items = (1..count).joinToString(",") { """{"full_name":"me/r$page-$it","archived":${it == 1}}""" }
                MiniHttp.Resp(200, "[$items]".toByteArray())
            }
        }.use { api ->
            val repos = GitHubClient(api.base, TOKEN).listRepos()
            assertEquals(101, repos.size)
            assertEquals(RepoInfo("me/r1-1", archived = true), repos[0])
            assertEquals(RepoInfo("me/r2-1", archived = true), repos[100])
            assertEquals(listOf(
                "/user/repos?per_page=100&sort=updated&page=1 auth=Bearer $TOKEN",
                "/user/repos?per_page=100&sort=updated&page=2 auth=Bearer $TOKEN",
            ), seen.toList())
            try {
                GitHubClient(api.base, null).listRepos(); org.junit.Assert.fail()
            } catch (e: ManagerException) {
                assertTrue(e.text, e.text.contains("needs a GitHub token"))
            }
            assertEquals("no request without a token", 2, seen.size)
        }
    }

    /** API and "storage" are two local servers: the token must reach only the API one. */
    @Test
    fun tokenGoesOnlyToTheApiHostAndRedirectsDropIt() {
        val seen = Collections.synchronizedList(mutableListOf<String>())
        MiniHttp { req ->
            seen += "storage auth=${req.headers["authorization"]}"
            MiniHttp.Resp(200, "BINARY".toByteArray())
        }.use { storage ->
            MiniHttp { req ->
                seen += "api ${req.method} ${req.path}?${req.query} auth=${req.headers["authorization"]}"
                when {
                    req.path == "/repos/o/b/releases" && req.method == "GET" -> MiniHttp.Resp(200,
                        """[{"id":7,"tag_name":"v1.0.0","draft":false,"prerelease":true,"published_at":"2026-12-06T00:00:00Z","assets":[{"id":11,"name":"bot.json","size":6}]}]""".toByteArray())
                    req.path == "/repos/o/b/releases/assets/11" -> MiniHttp.Resp(302, headers = mapOf("Location" to "${storage.base}/blob?sig=1"))
                    req.path == "/repos/o/b/releases/9/assets" -> MiniHttp.Resp(201,
                        """{"id":55,"name":"${req.query?.substringAfter("name=")}","size":${req.body.size}}""".toByteArray())
                    req.path == "/repos/o/b/labels" -> MiniHttp.Resp(422, """{"message":"already_exists"}""".toByteArray())
                    req.path == "/repos/o/b/issues" && req.method == "POST" -> {
                        val body = Json.parseObject(String(req.body))
                        MiniHttp.Resp(201, """{"number":3,"html_url":"https://github.com/o/b/issues/3","body":${Json.stringify(body["body"])}}""".toByteArray())
                    }
                    req.path == "/repos/o/b/issues" -> MiniHttp.Resp(200,
                        """[{"number":1,"html_url":"u1","body":"x"},{"number":2,"html_url":"u2","body":"y","pull_request":{}}]""".toByteArray())
                    req.path == "/repos/o/missing/releases" -> MiniHttp.Resp(404)
                    else -> MiniHttp.Resp(500)
                }
            }.use { api ->
                val gh = GitHubClient(api.base, TOKEN)
                val rel = gh.listReleases("o/b").single()
                assertTrue(rel.prerelease)
                val out = ByteArrayOutputStream()
                assertEquals(6L, gh.download("o/b", rel.assets[0], out, 6))
                assertEquals("BINARY", out.toString())
                try {
                    gh.download("o/b", rel.assets[0], ByteArrayOutputStream(), 3); org.junit.Assert.fail()
                } catch (e: ManagerException) {
                    assertTrue(e.text, e.text.contains("larger"))
                }
                val asset = gh.uploadAsset("o/b", 9, "fillwords-r 1.zip", "application/zip", "zipbytes".toByteArray())
                assertEquals(55L to 8L, asset.id to asset.size)
                gh.ensureLabel("o/b", "bot-failure", "d73a4a", "x") // 422 = already exists, not an error
                assertEquals(listOf(1L), gh.openIssues("o/b", "bot-failure").map { it.number }) // pull requests filtered
                assertEquals(3L, gh.createIssue("o/b", "t", "body `x`", listOf("bot-failure")).number)
                try {
                    gh.listReleases("o/missing"); org.junit.Assert.fail()
                } catch (e: ManagerException) {
                    assertTrue(e.text, e.text.contains("404"))
                }
                try {
                    GitHubClient(api.base, null).listReleases("o/missing"); org.junit.Assert.fail()
                } catch (e: ManagerException) {
                    assertTrue(e.text, e.text.contains("private repos need a GitHub token"))
                }
                assertEquals(listOf("storage auth=null", "storage auth=null"), seen.filter { it.startsWith("storage") })
                val apiCalls = seen.filter { it.startsWith("api") }
                assertTrue(apiCalls.toString(), apiCalls.dropLast(1).all { it.endsWith("auth=Bearer $TOKEN") })
                assertTrue("no token sent by a client without one", apiCalls.last().endsWith("auth=null"))
                assertTrue(apiCalls.any { it.contains("labels=bot-failure") })
                assertTrue(apiCalls.any { it.contains("name=fillwords-r%201.zip") })
                assertFalse(gh.toString().contains(TOKEN))
            }
        }
    }
}
