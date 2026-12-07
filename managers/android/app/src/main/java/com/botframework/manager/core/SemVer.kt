package com.botframework.manager.core

/** SemVer 2.0 with precedence ordering; build metadata is ignored. Same rules as the Windows manager. */
data class SemVer(val major: Long, val minor: Long, val patch: Long, val pre: List<String>) : Comparable<SemVer> {
    override fun compareTo(other: SemVer): Int {
        compareValues(major, other.major).let { if (it != 0) return it }
        compareValues(minor, other.minor).let { if (it != 0) return it }
        compareValues(patch, other.patch).let { if (it != 0) return it }
        if (pre.isEmpty() && other.pre.isEmpty()) return 0
        if (pre.isEmpty()) return 1
        if (other.pre.isEmpty()) return -1
        for ((a, b) in pre.zip(other.pre)) {
            val x = a.toULongOrNull()
            val y = b.toULongOrNull()
            val ord = when {
                x != null && y != null -> x.compareTo(y)
                x != null -> -1
                y != null -> 1
                else -> a.compareTo(b)
            }
            if (ord != 0) return ord
        }
        return pre.size.compareTo(other.pre.size)
    }

    companion object {
        fun parse(input: String): SemVer? {
            val s = input.substringBefore('+')
            val dash = s.indexOf('-')
            val core = if (dash >= 0) s.substring(0, dash) else s
            val preText = if (dash >= 0) s.substring(dash + 1) else null
            val nums = core.split('.')
            if (nums.size != 3) return null
            val n = LongArray(3)
            for ((i, part) in nums.withIndex()) {
                if (part.isEmpty() || (part.length > 1 && part.startsWith('0'))) return null
                if (!part.all { it in '0'..'9' }) return null
                n[i] = part.toLongOrNull() ?: return null
            }
            val pre = if (preText == null) emptyList() else {
                val ids = preText.split('.')
                val ok = ids.all { id ->
                    id.isNotEmpty() && id.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '-' } &&
                        !(id.length > 1 && id.startsWith('0') && id.all { it in '0'..'9' })
                }
                if (!ok) return null
                ids
            }
            return SemVer(n[0], n[1], n[2], pre)
        }
    }
}
