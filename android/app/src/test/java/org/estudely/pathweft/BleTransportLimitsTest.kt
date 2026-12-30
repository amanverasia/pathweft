package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Test
import java.lang.reflect.Field

/**
 * E-129 / D-142: builds the real Android radio without a phone (the JVM cannot construct Android
 * Bluetooth or Context types) and checks limits() returns the configured limits instead of
 * calling itself forever.
 */
class BleTransportLimitsTest {
    @Test fun radioLimitsReturnsTheConfiguredLimitsWithoutRecursing() {
        val unsafeClass = Class.forName("sun.misc.Unsafe")
        val unsafe = unsafeClass.getDeclaredField("theUnsafe").apply { isAccessible = true }.get(null)
        val allocate = unsafeClass.getMethod("allocateInstance", Class::class.java)
        val radio = allocate.invoke(unsafe, AndroidBleRadio::class.java) as AndroidBleRadio
        val offset = unsafeClass.getMethod("objectFieldOffset", Field::class.java)
        val put = unsafeClass.getMethod("putObject", Any::class.java, Long::class.javaPrimitiveType, Any::class.java)
        val lock = Any()
        val configured = BleLinkLimits(total = 9, keptAccepted = 4, keptDialled = 5)
        val source: () -> BleLinkLimits = { configured }
        put.invoke(unsafe, radio, offset.invoke(unsafe, AndroidBleRadio::class.java.getDeclaredField("lock")), lock)
        put.invoke(unsafe, radio, offset.invoke(unsafe, AndroidBleRadio::class.java.getDeclaredField("limitSource")), source)
        assertEquals(configured, radio.limits())
        // No host yet: repeat still returns the constructor property, not a stack overflow.
        assertEquals(configured, radio.limits())
        assertEquals(emptyList<BleLinkTable.LinkStatus>(), radio.links())
        assertEquals(0, radio.dialled())
    }
}
