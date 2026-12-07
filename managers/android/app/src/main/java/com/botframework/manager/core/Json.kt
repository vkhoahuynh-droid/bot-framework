package com.botframework.manager.core

/**
 * Small dependency-free JSON codec used by the pure core (it runs unchanged on the JVM for unit
 * tests and on Android, where `org.json` is not available off-device).
 *
 * Values: `null`, [Boolean], [Long] (integers), [Double], [String], [List] and [Map] (insertion
 * ordered). Compact output matches `serde_json::to_string`, so fingerprints computed here equal
 * the Windows manager's for the same input.
 */
object Json {
    class ParseException(message: String) : Exception(message)

    fun parse(text: String): Any? {
        val p = Parser(text)
        p.ws()
        val v = p.value(0)
        p.ws()
        if (!p.end()) throw p.err("trailing characters")
        return v
    }

    fun parse(bytes: ByteArray): Any? = parse(bytes.toString(Charsets.UTF_8))

    /** Parses and requires a JSON object. */
    @Suppress("UNCHECKED_CAST")
    fun parseObject(text: String): Map<String, Any?> =
        parse(text) as? Map<String, Any?> ?: throw ParseException("expected a JSON object")

    fun stringify(v: Any?): String = StringBuilder().also { write(it, v, null, 0) }.toString()

    /** Two-space indentation, like `serde_json::to_string_pretty`. */
    fun pretty(v: Any?): String = StringBuilder().also { write(it, v, "  ", 0) }.toString()

    private fun write(sb: StringBuilder, v: Any?, indent: String?, level: Int) {
        when (v) {
            null -> sb.append("null")
            is Boolean -> sb.append(if (v) "true" else "false")
            is Int, is Long, is Short, is Byte -> sb.append((v as Number).toLong())
            is Double, is Float -> {
                val d = (v as Number).toDouble()
                require(!d.isNaN() && !d.isInfinite()) { "JSON cannot hold $d" }
                if (d == Math.floor(d) && Math.abs(d) < 1e15) sb.append(d.toLong()).append(".0")
                else sb.append(d)
            }
            is String -> quote(sb, v)
            is Map<*, *> -> {
                if (v.isEmpty()) {
                    sb.append("{}"); return
                }
                sb.append('{')
                var first = true
                for ((k, value) in v) {
                    if (!first) sb.append(',')
                    first = false
                    newline(sb, indent, level + 1)
                    quote(sb, k.toString())
                    sb.append(':')
                    if (indent != null) sb.append(' ')
                    write(sb, value, indent, level + 1)
                }
                newline(sb, indent, level)
                sb.append('}')
            }
            is Iterable<*> -> {
                val list = v.toList()
                if (list.isEmpty()) {
                    sb.append("[]"); return
                }
                sb.append('[')
                list.forEachIndexed { i, item ->
                    if (i > 0) sb.append(',')
                    newline(sb, indent, level + 1)
                    write(sb, item, indent, level + 1)
                }
                newline(sb, indent, level)
                sb.append(']')
            }
            is Array<*> -> write(sb, v.toList(), indent, level)
            is JsonWritable -> write(sb, v.toJson(), indent, level)
            else -> throw IllegalArgumentException("cannot write ${v::class.java.name} as JSON")
        }
    }

    private fun newline(sb: StringBuilder, indent: String?, level: Int) {
        if (indent == null) return
        sb.append('\n')
        repeat(level) { sb.append(indent) }
    }

    /** serde_json escaping: `"` `\\`, short escapes for \b \f \n \r \t, `\u00xx` otherwise. */
    fun quote(sb: StringBuilder, s: String) {
        sb.append('"')
        for (c in s) {
            when (c) {
                '"' -> sb.append("\\\"")
                '\\' -> sb.append("\\\\")
                '\b' -> sb.append("\\b")
                '\u000C' -> sb.append("\\f")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                else -> if (c < ' ') sb.append(String.format("\\u%04x", c.code)) else sb.append(c)
            }
        }
        sb.append('"')
    }

    private class Parser(val s: String) {
        var i = 0

        fun end() = i >= s.length
        fun err(msg: String) = ParseException("$msg at offset $i")

        fun ws() {
            while (i < s.length && (s[i] == ' ' || s[i] == '\n' || s[i] == '\r' || s[i] == '\t')) i++
        }

        fun value(depth: Int): Any? {
            if (depth > 200) throw err("nesting too deep")
            if (end()) throw err("unexpected end")
            return when (val c = s[i]) {
                '{' -> obj(depth)
                '[' -> arr(depth)
                '"' -> str()
                't' -> lit("true", true)
                'f' -> lit("false", false)
                'n' -> lit("null", null)
                else -> if (c == '-' || c in '0'..'9') num() else throw err("unexpected '$c'")
            }
        }

        fun lit(word: String, v: Any?): Any? {
            if (!s.startsWith(word, i)) throw err("bad literal")
            i += word.length
            return v
        }

        fun obj(depth: Int): Map<String, Any?> {
            val m = LinkedHashMap<String, Any?>()
            i++
            ws()
            if (!end() && s[i] == '}') {
                i++; return m
            }
            while (true) {
                ws()
                if (end() || s[i] != '"') throw err("expected a key")
                val k = str()
                ws()
                if (end() || s[i] != ':') throw err("expected ':'")
                i++
                ws()
                m[k] = value(depth + 1)
                ws()
                if (end()) throw err("unterminated object")
                when (s[i]) {
                    ',' -> i++
                    '}' -> {
                        i++; return m
                    }
                    else -> throw err("expected ',' or '}'")
                }
            }
        }

        fun arr(depth: Int): List<Any?> {
            val l = ArrayList<Any?>()
            i++
            ws()
            if (!end() && s[i] == ']') {
                i++; return l
            }
            while (true) {
                ws()
                l.add(value(depth + 1))
                ws()
                if (end()) throw err("unterminated array")
                when (s[i]) {
                    ',' -> i++
                    ']' -> {
                        i++; return l
                    }
                    else -> throw err("expected ',' or ']'")
                }
            }
        }

        fun str(): String {
            val sb = StringBuilder()
            i++
            while (true) {
                if (end()) throw err("unterminated string")
                val c = s[i++]
                when {
                    c == '"' -> return sb.toString()
                    c == '\\' -> {
                        if (end()) throw err("bad escape")
                        when (val e = s[i++]) {
                            '"' -> sb.append('"')
                            '\\' -> sb.append('\\')
                            '/' -> sb.append('/')
                            'b' -> sb.append('\b')
                            'f' -> sb.append('\u000C')
                            'n' -> sb.append('\n')
                            'r' -> sb.append('\r')
                            't' -> sb.append('\t')
                            'u' -> {
                                if (i + 4 > s.length) throw err("bad \\u escape")
                                val hex = s.substring(i, i + 4)
                                sb.append(hex.toIntOrNull(16)?.toChar() ?: throw err("bad \\u escape"))
                                i += 4
                            }
                            else -> throw err("bad escape '\\$e'")
                        }
                    }
                    c < ' ' -> throw err("control character in string")
                    else -> sb.append(c)
                }
            }
        }

        fun num(): Any {
            val start = i
            if (s[i] == '-') i++
            while (i < s.length && s[i] in '0'..'9') i++
            var isFloat = false
            if (i < s.length && s[i] == '.') {
                isFloat = true
                i++
                while (i < s.length && s[i] in '0'..'9') i++
            }
            if (i < s.length && (s[i] == 'e' || s[i] == 'E')) {
                isFloat = true
                i++
                if (i < s.length && (s[i] == '+' || s[i] == '-')) i++
                while (i < s.length && s[i] in '0'..'9') i++
            }
            val t = s.substring(start, i)
            if (t == "-" || t.isEmpty()) throw err("bad number")
            if (!isFloat) t.toLongOrNull()?.let { return it }
            return t.toDoubleOrNull() ?: throw err("bad number '$t'")
        }
    }
}

/** Something that knows its own JSON form. */
interface JsonWritable {
    fun toJson(): Any?
}

// Typed accessors for parsed JSON objects. They never throw: a wrong type reads as missing.
fun Map<String, Any?>.str(key: String): String? = this[key] as? String
fun Map<String, Any?>.long(key: String): Long? = when (val v = this[key]) {
    is Long -> v
    is Int -> v.toLong()
    is Double -> if (v == Math.floor(v) && !v.isInfinite()) v.toLong() else null
    else -> null
}
fun Map<String, Any?>.bool(key: String): Boolean? = this[key] as? Boolean
@Suppress("UNCHECKED_CAST")
fun Map<String, Any?>.obj(key: String): Map<String, Any?>? = this[key] as? Map<String, Any?>
fun Map<String, Any?>.list(key: String): List<Any?>? = this[key] as? List<Any?>
fun Map<String, Any?>.strings(key: String): List<String>? =
    list(key)?.let { l -> if (l.all { it is String }) l.map { it as String } else null }
