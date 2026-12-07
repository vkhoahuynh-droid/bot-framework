package com.botframework.manager.core

import java.io.OutputStream

data class ReleaseAsset(val id: Long, val name: String, val size: Long) {
    companion object {
        fun fromJson(m: Map<String, Any?>): ReleaseAsset? {
            val id = m.long("id") ?: return null
            val name = m.str("name") ?: return null
            return ReleaseAsset(id, name, m.long("size") ?: 0)
        }
    }
}

data class Release(
    val id: Long,
    val tagName: String,
    val draft: Boolean,
    val prerelease: Boolean,
    val publishedAt: String?,
    val assets: List<ReleaseAsset>,
) {
    fun asset(name: String): ReleaseAsset? = assets.firstOrNull { it.name == name }

    companion object {
        fun fromJson(m: Map<String, Any?>): Release = Release(
            id = m.long("id") ?: 0,
            tagName = m.str("tag_name") ?: fail("release without tag_name"),
            draft = m.bool("draft") ?: false,
            prerelease = m.bool("prerelease") ?: false,
            publishedAt = m.str("published_at"),
            assets = (m.list("assets") ?: emptyList()).mapNotNull { a ->
                @Suppress("UNCHECKED_CAST")
                (a as? Map<String, Any?>)?.let(ReleaseAsset::fromJson)
            },
        )
    }
}

data class Issue(val number: Long, val htmlUrl: String, val body: String?, val isPullRequest: Boolean) {
    companion object {
        fun fromJson(m: Map<String, Any?>): Issue = Issue(
            number = m.long("number") ?: fail("issue without number"),
            htmlUrl = m.str("html_url") ?: "",
            body = m.str("body"),
            isPullRequest = m["pull_request"] != null,
        )
    }
}

/** A repository the token can read (`GET /user/repos`). */
data class RepoInfo(val fullName: String, val archived: Boolean = false) {
    companion object {
        fun fromJson(m: Map<String, Any?>): RepoInfo? {
            val name = m.str("full_name") ?: return null
            return RepoInfo(name, m.bool("archived") ?: false)
        }
    }
}

/** Lists the repositories the saved token can read (bot discovery). */
fun interface RepoLister {
    fun listRepos(): List<RepoInfo>
}

/** Where releases come from. The GitHub client is the real one; tests use an in-memory source. */
interface ReleaseSource {
    fun listReleases(repo: String): List<Release>

    /** Streams an asset into `out`, failing if it is larger than `maxBytes`. Returns bytes written. */
    fun download(repo: String, asset: ReleaseAsset, out: OutputStream, maxBytes: Long): Long
}

/** GitHub writes for the fix loop (draft release with bundles, labels, `bot-failure` issues). */
interface GitHubWrite {
    fun hasToken(): Boolean
    fun findDraftRelease(repo: String, tag: String): Release?
    fun createDraftRelease(repo: String, tag: String, name: String, body: String): Release
    fun deleteAsset(repo: String, assetId: Long)
    fun uploadAsset(repo: String, releaseId: Long, name: String, contentType: String, bytes: ByteArray): ReleaseAsset
    /** Creates the label unless it already exists. */
    fun ensureLabel(repo: String, name: String, color: String, description: String)
    /** Open issues (not pull requests) carrying `label`. */
    fun openIssues(repo: String, label: String): List<Issue>
    fun createIssue(repo: String, title: String, body: String, labels: List<String>): Issue
    fun commentIssue(repo: String, number: Long, body: String)
}

object Releases {
    /**
     * The channel comes from GitHub's `prerelease` flag, never from the version string:
     * `stable` takes the newest published non-pre-release, `beta` the newest published release of
     * any kind. Drafts and releases without a `bot.json` asset are ignored. GitHub lists newest
     * first; a strictly later publish date wins over list order.
     */
    fun select(releases: List<Release>, channel: Channel): Release? {
        var best: Release? = null
        for (r in releases) {
            if (r.draft || r.asset(Manifest.MANIFEST_FILE) == null) continue
            if (channel == Channel.STABLE && r.prerelease) continue
            val b = best
            if (b == null || (r.publishedAt ?: "") > (b.publishedAt ?: "")) best = r
        }
        return best
    }
}
