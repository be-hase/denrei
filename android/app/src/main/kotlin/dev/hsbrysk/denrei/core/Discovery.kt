package dev.hsbrysk.denrei.core

import android.annotation.SuppressLint
import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.os.ext.SdkExtensions
import java.net.Inet6Address
import java.net.InetAddress
import java.util.concurrent.Executor

/** A `_denrei._tcp` service on the network, with where it answers. */
data class Service(val name: String, val addrs: List<String>)

/**
 * Looks for the services of denrei on the local network, and says which are there each time that
 * changes. On the main thread.
 */
class Discovery(context: Context, private val main: Executor, private val found: (List<Service>) -> Unit) {
    private val nsd = context.getSystemService(NsdManager::class.java)
    private val services = sortedMapOf<String, Service>()
    private var listener: Listener? = null
    private val following = mutableMapOf<String, NsdManager.ServiceInfoCallback>()

    /** Waiting to be resolved, one at a time, which is all the system takes. */
    private val waiting = ArrayDeque<NsdServiceInfo>()
    private var resolving = false

    /** The one being resolved, unless it went away meanwhile. */
    private var asked: String? = null

    fun start() {
        if (listener != null) return
        listener = Listener().also { nsd.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, it) }
    }

    /** The core keeps the latest addresses: a quick return tries them at once. */
    fun stop() {
        val listener = listener ?: return
        this.listener = null
        runCatching { nsd.stopServiceDiscovery(listener) }
        if (follows) following.values.forEach { runCatching { nsd.unregisterServiceInfoCallback(it) } }
        following.clear()
        waiting.clear()
        services.clear()
    }

    private inner class Listener : NsdManager.DiscoveryListener {
        private fun ifCurrent(run: () -> Unit) = main.execute { if (listener === this) run() }

        override fun onServiceFound(info: NsdServiceInfo) = ifCurrent { if (follows) follow(info) else enqueue(info) }

        override fun onServiceLost(info: NsdServiceInfo) = ifCurrent { drop(info.serviceName) }

        override fun onDiscoveryStarted(type: String) = Unit

        override fun onDiscoveryStopped(type: String) = Unit

        override fun onStartDiscoveryFailed(type: String, code: Int) = ifCurrent { listener = null }

        override fun onStopDiscoveryFailed(type: String, code: Int) = Unit
    }

    private fun drop(name: String) {
        waiting.removeAll { it.serviceName == name }
        if (asked == name) asked = null
        if (follows) following.remove(name)?.let { runCatching { nsd.unregisterServiceInfoCallback(it) } }
        if (services.remove(name) != null) found(services.values.toList())
    }

    private fun took(info: NsdServiceInfo) {
        @Suppress("DEPRECATION")
        val hosts = if (follows) info.hostAddresses else listOfNotNull(info.host)
        val service = Service(info.serviceName, hosts.mapNotNull { address(it, info.port) })
        if (service.addrs.isEmpty() || services.put(service.name, service) == service) return
        found(services.values.toList())
    }

    @SuppressLint("NewApi") // Only called where it is there ([follows]).
    private fun follow(info: NsdServiceInfo) {
        val name = info.serviceName
        if (name in following) return
        val callback = object : NsdManager.ServiceInfoCallback {
            private fun ifCurrent(run: () -> Unit) = main.execute { if (following[name] === this) run() }

            override fun onServiceUpdated(info: NsdServiceInfo) = ifCurrent { took(info) }

            override fun onServiceLost() = ifCurrent { drop(name) }

            override fun onServiceInfoCallbackRegistrationFailed(code: Int) = ifCurrent { following.remove(name) }

            override fun onServiceInfoCallbackUnregistered() = Unit
        }
        following[name] = callback
        nsd.registerServiceInfoCallback(info, main, callback)
    }

    private fun enqueue(info: NsdServiceInfo) {
        waiting.addLast(info)
        resolveNext()
    }

    private fun resolveNext() {
        if (resolving) return
        val next = waiting.removeFirstOrNull() ?: return
        resolving = true
        asked = next.serviceName
        val by = listener
        fun done(info: NsdServiceInfo?) = main.execute {
            resolving = false
            if (listener === by && info != null && asked == next.serviceName) took(info)
            resolveNext()
        }
        @Suppress("DEPRECATION")
        nsd.resolveService(
            next,
            object : NsdManager.ResolveListener {
                override fun onServiceResolved(info: NsdServiceInfo) = done(info)

                override fun onResolveFailed(info: NsdServiceInfo, code: Int) = done(null)
            },
        )
    }

    companion object {
        private const val TYPE = "_denrei._tcp"

        /** The system says where a service is as that changes. */
        private val follows = Build.VERSION.SDK_INT >= 34 ||
            Build.VERSION.SDK_INT >= 33 && SdkExtensions.getExtensionVersion(Build.VERSION_CODES.TIRAMISU) >= 7

        /** As the core reads a socket address. */
        fun address(host: InetAddress, port: Int): String? = when {
            host is Inet6Address && host.isLinkLocalAddress ->
                host.scopeId.takeIf { it > 0 }?.let { "[${host.hostAddress!!.substringBefore('%')}%$it]:$port" }
            host is Inet6Address -> "[${host.hostAddress!!.substringBefore('%')}]:$port"
            else -> "${host.hostAddress}:$port"
        }
    }
}
