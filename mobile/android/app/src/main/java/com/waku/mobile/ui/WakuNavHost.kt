package com.waku.mobile.ui

import android.net.Uri
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import com.waku.mobile.data.PendingDeepLink
import com.waku.mobile.ui.screens.QrScannerScreen
import com.waku.mobile.ui.screens.SessionsScreen
import com.waku.mobile.ui.screens.SettingsScreen
import com.waku.mobile.ui.screens.TerminalScreen

private object Routes {
    const val SESSIONS = "sessions"
    const val SETTINGS = "settings"
    const val PAIR = "pair?uri={uri}"
    const val TERMINAL = "terminal/{hostId}/{sessionId}/{runtimeId}"

    fun pairRoute(uri: String? = null): String {
        val encoded = if (uri.isNullOrBlank()) "" else Uri.encode(uri)
        return "pair?uri=$encoded"
    }

    fun terminalRoute(hostId: String, sessionId: String, runtimeId: String): String {
        return "terminal/${Uri.encode(hostId)}/${Uri.encode(sessionId)}/${Uri.encode(runtimeId)}"
    }
}

@Composable
fun WakuNavHost(
    viewModel: AppViewModel,
) {
    val navController = rememberNavController()
    val snackbarHostState = remember { SnackbarHostState() }

    val pendingDeepLink by viewModel.pendingDeepLink.collectAsStateWithLifecycle()
    val sessions by viewModel.sessions.collectAsStateWithLifecycle()
    val pairingState by viewModel.pairingState.collectAsStateWithLifecycle()

    LaunchedEffect(Unit) {
        viewModel.toastMessages.collect { message ->
            snackbarHostState.showSnackbar(message)
        }
    }

    LaunchedEffect(pendingDeepLink, sessions) {
        when (val link = pendingDeepLink) {
            is PendingDeepLink.PairUri -> {
                viewModel.consumeDeepLink()
                navController.navigate(Routes.pairRoute(link.uri)) {
                    launchSingleTop = true
                }
            }

            is PendingDeepLink.OpenSession -> {
                val matched = sessions.firstOrNull {
                    it.hostId == link.hostId && it.sessionId == link.sessionId
                }
                if (matched != null) {
                    viewModel.consumeDeepLink()
                    navController.navigate(
                        Routes.terminalRoute(matched.hostId, matched.sessionId, matched.runtimeId),
                    ) {
                        launchSingleTop = true
                    }
                } else {
                    // Refresh sessions once in case notification arrived while app was cold
                    viewModel.refreshAll()
                }
            }

            null -> Unit
        }
    }

    Box(modifier = Modifier.fillMaxSize()) {
        NavHost(
            navController = navController,
            startDestination = Routes.SESSIONS,
            modifier = Modifier.fillMaxSize(),
        ) {
            composable(Routes.SESSIONS) {
                SessionsScreen(
                    viewModel = viewModel,
                    onOpenSession = { hostId, sessionId, runtimeId ->
                        navController.navigate(Routes.terminalRoute(hostId, sessionId, runtimeId)) {
                            launchSingleTop = true
                        }
                    },
                    onOpenSettings = {
                        navController.navigate(Routes.SETTINGS) {
                            launchSingleTop = true
                        }
                    },
                    onOpenPairing = {
                        viewModel.clearPairingError()
                        navController.navigate(Routes.pairRoute()) {
                            launchSingleTop = true
                        }
                    },
                )
            }

            composable(
                route = Routes.TERMINAL,
                arguments = listOf(
                    navArgument("hostId") { type = NavType.StringType },
                    navArgument("sessionId") { type = NavType.StringType },
                    navArgument("runtimeId") { type = NavType.StringType },
                ),
            ) { entry ->
                val hostId = Uri.decode(entry.arguments?.getString("hostId").orEmpty())
                val sessionId = Uri.decode(entry.arguments?.getString("sessionId").orEmpty())
                val runtimeId = Uri.decode(entry.arguments?.getString("runtimeId").orEmpty())

                TerminalScreen(
                    viewModel = viewModel,
                    hostId = hostId,
                    sessionId = sessionId,
                    runtimeId = runtimeId,
                    onSwitchSession = { nextHostId, nextSessionId, nextRuntimeId ->
                        navController.navigate(
                            Routes.terminalRoute(nextHostId, nextSessionId, nextRuntimeId),
                        ) {
                            popUpTo(Routes.SESSIONS) { inclusive = false }
                            launchSingleTop = true
                        }
                    },
                    onBack = {
                        viewModel.detachActiveTerminal()
                        navController.popBackStack()
                    },
                )
            }

            composable(Routes.SETTINGS) {
                SettingsScreen(
                    viewModel = viewModel,
                    onOpenPairing = {
                        viewModel.clearPairingError()
                        navController.navigate(Routes.pairRoute()) {
                            launchSingleTop = true
                        }
                    },
                    onBack = { navController.popBackStack() },
                )
            }

            composable(
                route = Routes.PAIR,
                arguments = listOf(
                    navArgument("uri") {
                        type = NavType.StringType
                        defaultValue = ""
                    },
                ),
            ) { entry ->
                val initialUri = Uri.decode(entry.arguments?.getString("uri").orEmpty())
                    .takeIf { it.isNotBlank() }

                QrScannerScreen(
                    initialPairingUri = initialUri,
                    isPairing = pairingState.isPairing,
                    errorMessage = pairingState.errorMessage,
                    onPairWithUri = { uri, deviceName ->
                        viewModel.pairWithUri(uri, deviceName) {
                            navController.popBackStack(Routes.SESSIONS, inclusive = false)
                        }
                    },
                    onPairManual = { url, secret, deviceName ->
                        viewModel.pairManual(url, secret, deviceName) {
                            navController.popBackStack(Routes.SESSIONS, inclusive = false)
                        }
                    },
                    onClearError = { viewModel.clearPairingError() },
                    onBack = { navController.popBackStack() },
                )
            }
        }

        SnackbarHost(
            hostState = snackbarHostState,
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .navigationBarsPadding()
                .padding(bottom = 8.dp),
        )
    }
}
