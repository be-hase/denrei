package dev.hsbrysk.denrei.core

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import java.util.concurrent.Executor

/** The network as it is: the interfaces, the one in use first. */
data class NetworkState(val interfaces: List<String>, val cellularOnly: Boolean)

/** Says how the network is, each time that changes. On the main thread. */
class NetworkWatch(context: Context, private val main: Executor, private val changed: (NetworkState) -> Unit) {
    private val connectivity = context.getSystemService(ConnectivityManager::class.java)
    private val names = mutableMapOf<Network, String>()
    private val cellular = mutableMapOf<Network, Boolean>()
    private var inUse: Network? = null
    private var last: NetworkState? = null
    private var callbacks = emptyList<ConnectivityManager.NetworkCallback>()

    fun start() {
        if (callbacks.isNotEmpty()) return
        val all = object : ConnectivityManager.NetworkCallback() {
            override fun onLinkPropertiesChanged(network: Network, link: LinkProperties) = update(this) {
                link.interfaceName?.let { names[network] = it }
            }

            override fun onCapabilitiesChanged(network: Network, can: NetworkCapabilities) = update(this) {
                cellular[network] = can.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
            }

            override fun onLost(network: Network) = update(this) {
                names -= network
                cellular -= network
            }
        }
        val default = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = update(this) { inUse = network }

            override fun onLost(network: Network) = update(this) { if (inUse == network) inUse = null }
        }
        callbacks = listOf(all, default)
        val request = NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build()
        connectivity.registerNetworkCallback(request, all)
        connectivity.registerDefaultNetworkCallback(default)
    }

    fun stop() {
        callbacks.forEach(connectivity::unregisterNetworkCallback)
        callbacks = emptyList()
        names.clear()
        cellular.clear()
        inUse = null
        last = null
    }

    private fun update(from: ConnectivityManager.NetworkCallback, change: () -> Unit) = main.execute {
        if (from !in callbacks) return@execute
        change()
        // Known once both are.
        val known = names.keys.filter { it in cellular }.sortedByDescending { it == inUse }
        val state = NetworkState(known.map { names.getValue(it) }, known.isNotEmpty() && known.all { cellular[it] == true })
        if (state == last) return@execute
        last = state
        changed(state)
    }
}
