package com.botframework.manager.core

import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.URL

/**
 * GitHub REST client on `HttpURLConnection` (no dependency; the same code runs in JVM tests).
 *
 * The token is sent only to the API host and to the upload host. Redirects are followed by hand
 * and the redirected request (signed release-storage URL) never carries the token. The token is
 * never logged and is redacted from [toString].
 */
class GitHubClient(apiBase: String, token: String?) : ReleaseSource, GitHubWrite, RepoLister {
    private val apiBase = apiBase.trimEnd('/')
    private val uploadBase = uploadBase(apiBase)
    private val token: String? = token?.trim()?.takeIf { it.isNotEmpty() }

    override fun toString(): String = "GitHubClient(api=$apiBase, upload=$uploadBase, token=${if (token != null) "<redacted>" else "none"})"

    override fun hasToken(): Boolean = token != null

    private class HttpError(val status: Int?, message: String) : IOException(message)

    private fun open(url: String, method: String, accept: String, withToken: Boolean): HttpURLConnection {
        val c = URL(url).openConnection() as HttpURLConnection
        c.requestMethod = method
        c.instanceFollowRedirects = false
        c.connectTimeout = 20_000
        c.readTimeout = 120_000
        c.useCaches = false
        c.setRequestProperty("Accept", accept)
        c.setRequestProperty("User-Agent", USER_AGENT)
        if (withToken) {
            // Only ever called with URLs built from apiBase or uploadBase.
            require(url.startsWith("$apiBase/") || url.startsWith("$uploadBase/")) { "token request to a foreign host" }
            c.setRequestProperty("X-GitHub-Api-Version", "2022-11-28")
            token?.let { c.setRequestProperty("Authorization", "Bearer $it") }
        }
        return c
    }

    private fun describe(what: String, status: Int, body: ByteArray?): String = when (status) {
        401 -> "$what: GitHub rejected the token (401)"
        403 -> "$what: forbidden or rate limited (403)"
        404 -> if (token == null) "$what: not found (404); private repos need a GitHub token"
        else "$what: not found (404); check the repo name and the token's access"
        else -> {
            val msg = body?.let { b ->
                runCatching { Json.parseObject(b.toString(Charsets.UTF_8)).str("message") }.getOrNull()
            }?.take(200)?.let { ": $it" } ?: ""
            "$what: HTTP $status$msg"
        }
    }

    private fun readAll(input: InputStream?, max: Long): ByteArray {
        if (input == null) return ByteArray(0)
        val out = ByteArrayOutputStream()
        input.use { Util.copyLimited(it, out, max) }
        return out.toByteArray()
    }

    /** One authenticated call. Returns (status, body); non-2xx statuses raise [HttpError]. */
    private fun send(what: String, method: String, url: String, body: Pair<String, ByteArray>?, okStatuses: Set<Int>): Pair<Int, ByteArray> {
        val c = open(url, method, "application/vnd.github+json", withToken = true)
        try {
            if (body != null) {
                c.doOutput = true
                c.setRequestProperty("Content-Type", body.first)
                c.setFixedLengthStreamingMode(body.second.size)
                c.outputStream.use { it.write(body.second) }
            }
            val status = try {
                c.responseCode
            } catch (e: IOException) {
                throw HttpError(null, "$what: ${e.javaClass.simpleName}: ${e.message}")
            }
            if (status !in okStatuses) {
                val err = runCatching { readAll(c.errorStream, 1 shl 20) }.getOrNull()
                throw HttpError(status, describe(what, status, err))
            }
            return status to readAll(c.inputStream, 16L shl 20)
        } finally {
            c.disconnect()
        }
    }

    private fun jsonCall(what: String, method: String, path: String, body: Any?, ok: Set<Int>): Any? {
        val bytes = body?.let { "application/json" to Json.stringify(it).toByteArray(Charsets.UTF_8) }
        val (_, out) = try {
            send(what, method, "$apiBase$path", bytes, ok)
        } catch (e: HttpError) {
            fail(e.text)
        }
        return try {
            Json.parse(out)
        } catch (e: Json.ParseException) {
            fail("$what: bad JSON: ${e.text}")
        }
    }

    @Suppress("UNCHECKED_CAST")
    private fun objects(v: Any?, what: String): List<Map<String, Any?>> =
        (v as? List<*>)?.mapNotNull { it as? Map<String, Any?> } ?: fail("$what: expected a JSON array")

    @Suppress("UNCHECKED_CAST")
    private fun obj(v: Any?, what: String): Map<String, Any?> = v as? Map<String, Any?> ?: fail("$what: expected a JSON object")

    override fun listReleases(repo: String): List<Release> {
        val what = "list releases of $repo"
        return objects(jsonCall(what, "GET", "/repos/$repo/releases?per_page=50", null, setOf(200)), what).map(Release::fromJson)
    }

    /** Repositories the token can read, most recently updated first (`GET /user/repos`). */
    override fun listRepos(): List<RepoInfo> {
        if (token == null) fail("listing your repositories needs a GitHub token")
        val what = "list repositories"
        val out = mutableListOf<RepoInfo>()
        for (page in 1..MAX_REPO_PAGES) {
            val list = objects(jsonCall(what, "GET", "/user/repos?per_page=100&sort=updated&page=$page", null, setOf(200)), what)
            out += list.mapNotNull(RepoInfo::fromJson)
            if (list.size < 100) break
        }
        return out
    }

    override fun download(repo: String, asset: ReleaseAsset, out: OutputStream, maxBytes: Long): Long {
        val what = "download ${asset.name}"
        val first = open("$apiBase/repos/$repo/releases/assets/${asset.id}", "GET", "application/octet-stream", withToken = true)
        try {
            val status = first.responseCode
            if (status == 200) return first.inputStream.use { Util.copyLimited(it, out, maxBytes) }
            if (status !in REDIRECTS) fail(describe(what, status, runCatching { readAll(first.errorStream, 1 shl 20) }.getOrNull()))
            var next = URL(first.url, first.getHeaderField("Location") ?: fail("$what: redirect without Location"))
            // Signed storage URL: never send the token (the storage host rejects it, and the token
            // must not leave GitHub). Follow a bounded number of further redirects the same way.
            repeat(5) {
                val c = open(next.toString(), "GET", "application/octet-stream", withToken = false)
                try {
                    val s = c.responseCode
                    if (s == 200) return c.inputStream.use { Util.copyLimited(it, out, maxBytes) }
                    if (s !in REDIRECTS) fail("$what: HTTP $s from storage")
                    next = URL(c.url, c.getHeaderField("Location") ?: fail("$what: redirect without Location"))
                } finally {
                    c.disconnect()
                }
            }
            fail("$what: too many redirects")
        } catch (e: IOException) {
            fail("$what: ${e.message}")
        } finally {
            first.disconnect()
        }
    }

    override fun findDraftRelease(repo: String, tag: String): Release? {
        for (page in 1..10) {
            val what = "list releases of $repo"
            val list = objects(jsonCall(what, "GET", "/repos/$repo/releases?per_page=100&page=$page", null, setOf(200)), what).map(Release::fromJson)
            list.firstOrNull { it.draft && it.tagName == tag }?.let { return it }
            if (list.size < 100) break
        }
        return null
    }

    override fun createDraftRelease(repo: String, tag: String, name: String, body: String): Release {
        // A pre-release draft without bot.json: managers never install it, even if published.
        val what = "create draft release $tag on $repo"
        val req = linkedMapOf("tag_name" to tag, "name" to name, "body" to body, "draft" to true, "prerelease" to true)
        return Release.fromJson(obj(jsonCall(what, "POST", "/repos/$repo/releases", req, setOf(201)), what))
    }

    override fun deleteAsset(repo: String, assetId: Long) {
        val what = "delete asset $assetId on $repo"
        try {
            send(what, "DELETE", "$apiBase/repos/$repo/releases/assets/$assetId", null, setOf(200, 204))
        } catch (e: HttpError) {
            if (e.status != 404) fail(e.text)
        }
    }

    override fun uploadAsset(repo: String, releaseId: Long, name: String, contentType: String, bytes: ByteArray): ReleaseAsset {
        val what = "upload $name to $repo"
        val url = "$uploadBase/repos/$repo/releases/$releaseId/assets?name=${queryValue(name)}"
        val (_, out) = try {
            send(what, "POST", url, contentType to bytes, setOf(201))
        } catch (e: HttpError) {
            fail(e.text)
        }
        val m = try {
            obj(Json.parse(out), what)
        } catch (e: Json.ParseException) {
            fail("$what: bad JSON: ${e.text}")
        }
        return ReleaseAsset.fromJson(m) ?: fail("$what: bad asset JSON")
    }

    override fun ensureLabel(repo: String, name: String, color: String, description: String) {
        val what = "create label $name on $repo"
        val body = Json.stringify(linkedMapOf("name" to name, "color" to color, "description" to description)).toByteArray()
        try {
            send(what, "POST", "$apiBase/repos/$repo/labels", "application/json" to body, setOf(200, 201))
        } catch (e: HttpError) {
            if (e.status != 422) fail(e.text) // 422: the label already exists
        }
    }

    override fun openIssues(repo: String, label: String): List<Issue> {
        val out = mutableListOf<Issue>()
        for (page in 1..10) {
            val what = "list open issues of $repo"
            val list = objects(
                jsonCall(what, "GET", "/repos/$repo/issues?state=open&labels=${queryValue(label)}&per_page=100&page=$page", null, setOf(200)),
                what,
            ).map(Issue::fromJson)
            out += list.filter { !it.isPullRequest }
            if (list.size < 100) break
        }
        return out
    }

    override fun createIssue(repo: String, title: String, body: String, labels: List<String>): Issue {
        val what = "open an issue on $repo"
        val req = linkedMapOf("title" to title, "body" to body, "labels" to labels)
        return Issue.fromJson(obj(jsonCall(what, "POST", "/repos/$repo/issues", req, setOf(201)), what))
    }

    override fun commentIssue(repo: String, number: Long, body: String) {
        jsonCall("comment on $repo#$number", "POST", "/repos/$repo/issues/$number/comments", linkedMapOf("body" to body), setOf(201))
    }

    companion object {
        const val USER_AGENT = "bot-manager-android/" + MANAGER_VERSION
        private val REDIRECTS = setOf(301, 302, 303, 307, 308)
        /** Discovery looks at the 300 most recently updated repositories at most. */
        private const val MAX_REPO_PAGES = 3

        /** Percent-encodes a URL query value (RFC 3986 unreserved characters pass through). */
        fun queryValue(s: String): String = buildString {
            for (b in s.toByteArray(Charsets.UTF_8)) {
                val c = b.toInt() and 0xff
                if ((c in 'a'.code..'z'.code) || (c in 'A'.code..'Z'.code) || (c in '0'.code..'9'.code) || c == '-'.code || c == '.'.code || c == '_'.code || c == '~'.code) {
                    append(c.toChar())
                } else {
                    append('%').append("0123456789ABCDEF"[c ushr 4]).append("0123456789ABCDEF"[c and 15])
                }
            }
        }

        /** `uploads.github.com` for github.com, `/api/uploads` on GitHub Enterprise, else the API base (test stubs). */
        fun uploadBase(apiBase: String): String {
            val b = apiBase.trimEnd('/')
            return when {
                b == ManagerConfig.DEFAULT_API_BASE -> "https://uploads.github.com"
                b.endsWith("/api/v3") -> b.removeSuffix("/api/v3") + "/api/uploads"
                else -> b
            }
        }
    }
}
