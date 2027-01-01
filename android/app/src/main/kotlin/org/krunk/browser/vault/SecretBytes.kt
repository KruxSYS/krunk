package org.krunk.browser.vault

/*
 * Secrets in Kotlin are UTF-8 byte arrays (0.19.1): a ByteArray can be wiped, a String cannot.
 *
 * Who wipes an array: whoever made it, or got it as a return value, in `finally`. A function that
 * takes one (VaultBackend, VaultController, VaultPort, SyncController, the core behind them) only
 * reads it until it returns, also when it fails or its coroutine is cancelled, and keeps no
 * reference. That holds across threads: `withContext` returns only after its block has ended.
 */

/**
 * Runs [block] with the UTF-8 bytes of [text] and wipes them afterwards, whatever happened (an
 * error, a cancelled coroutine). Call it inside the coroutine that uses the bytes: one that is
 * cancelled before it starts must not leave an array behind.
 *
 * [text] itself stays until the garbage collector takes it. Each call says why it is a String:
 * "next milestone" (Krunk's own text fields, 0.19.1) or GeckoView, whose login API has no other type.
 */
inline fun <T> withSecret(text: String, block: (ByteArray) -> T): T {
    val bytes = text.encodeToByteArray()
    try {
        return block(bytes)
    } finally {
        bytes.fill(0)
    }
}

/** UTF-8 for secrets: straight between a CharArray and a ByteArray of exactly the right size. */
internal object Utf8 {
    /** The first [length] characters of [chars]. An unpaired surrogate becomes `?`, as in `String.encodeToByteArray`. */
    fun encode(chars: CharArray, length: Int = chars.size): ByteArray {
        var size = 0
        forEachCodePoint(chars, length) {
            size +=
                if (it < 0x80) {
                    1
                } else if (it < 0x800) {
                    2
                } else if (it < 0x10000) {
                    3
                } else {
                    4
                }
        }
        val out = ByteArray(size)
        var at = 0
        forEachCodePoint(chars, length) { c ->
            when {
                c < 0x80 -> out[at++] = c.toByte()

                c < 0x800 -> {
                    out[at++] = (0xC0 or (c shr 6)).toByte()
                    out[at++] = continuation(c)
                }

                c < 0x10000 -> {
                    out[at++] = (0xE0 or (c shr 12)).toByte()
                    out[at++] = continuation(c shr 6)
                    out[at++] = continuation(c)
                }

                else -> {
                    out[at++] = (0xF0 or (c shr 18)).toByte()
                    out[at++] = continuation(c shr 12)
                    out[at++] = continuation(c shr 6)
                    out[at++] = continuation(c)
                }
            }
        }
        return out
    }

    /** [bytes] must be valid UTF-8 (the core's always are); anything else is refused without quoting it. */
    fun decode(bytes: ByteArray): CharArray {
        // One UTF-16 unit per sequence, two for a four-byte one.
        val out = CharArray(
            bytes.sumOf { b ->
                (
                    if (isContinuation(b)) {
                        0
                    } else if (b.toInt() and 0xF8 ==
                        0xF0
                    ) {
                        2
                    } else {
                        1
                    }
                    ).toInt()
            },
        )
        var from = 0
        var to = 0
        while (from < bytes.size) {
            val lead = bytes[from].toInt() and 0xFF
            val more = when {
                lead < 0x80 -> 0
                lead and 0xE0 == 0xC0 -> 1
                lead and 0xF0 == 0xE0 -> 2
                lead and 0xF8 == 0xF0 -> 3
                else -> notUtf8(out)
            }
            if (from + more >= bytes.size) notUtf8(out)
            var c = if (more == 0) lead else lead and (0x3F shr more)
            for (i in 1..more) {
                val b = bytes[from + i]
                if (!isContinuation(b)) notUtf8(out)
                c = (c shl 6) or (b.toInt() and 0x3F)
            }
            from += more + 1
            to += Character.toChars(c, out, to)
        }
        return out
    }

    private fun notUtf8(partial: CharArray): Nothing {
        partial.fill('\u0000')
        throw IllegalArgumentException("not UTF-8")
    }

    private fun isContinuation(b: Byte) = b.toInt() and 0xC0 == 0x80

    private fun continuation(c: Int) = (0x80 or (c and 0x3F)).toByte()

    private inline fun forEachCodePoint(chars: CharArray, length: Int, each: (Int) -> Unit) {
        var i = 0
        while (i < length) {
            val c = chars[i++]
            when {
                !c.isSurrogate() -> each(c.code)

                c.isHighSurrogate() && i < length && chars[i].isLowSurrogate() -> each(
                    Character.toCodePoint(c, chars[i++]),
                )

                else -> each('?'.code)
            }
        }
    }
}
