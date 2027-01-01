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
import androidx.compose.runtime.rememberCoroutineScope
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
import com.waku.mobile.ui.screens.ChatScreen
import com.waku.mobile.ui.screens.SessionsScreen
import com.waku.mobile.ui.screens.SettingsScreen
import com.waku.mobile.ui.screens.TerminalScreen
import kotlinx.coroutines.launch
import uniffi.waku_mobile_core.ConnectionState

private object Routes {
    const val SESSIONS = "sessions"
    const val SETTINGS = "settings"
    const val CHAT = "chat/{hostId}/{chatId}"
    const val NEW_CHAT = "new-chat"
    const val PAIR = "pair"
    const val TERMINAL = "terminal/{hostId}/{sessionId}/{runtimeId}"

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
    val scope = rememberCoroutineScope()

    val pendingDeepLink by viewModel.pendingDeepLink.collectAsStateWithLifecycle()
    val connection by viewModel.connectionState.collectAsStateWithLifecycle()
    val pairingState by viewModel.pairingState.collectAsStateWithLifecycle()

    LaunchedEffect(Unit) {
        viewModel.toastMessages.collect { message ->
            snackbarHostState.showSnackbar(message)
        }
    }

    LaunchedEffect(pendingDeepLink, connection is ConnectionState.Online) {
        when (val link = pendingDeepLink) {
            is PendingDeepLink.PairUri -> {
                viewModel.consumeDeepLink()
                viewModel.previewPairing(link.uri)
                navController.navigate(Routes.PAIR) {
                    launchSingleTop = true
                }
            }

            is PendingDeepLink.OpenSession -> {
                if (connection !is ConnectionState.Online) return@LaunchedEffect
                val matched = viewModel.resolveSession(link)
                if (viewModel.pendingDeepLink.value != link) return@LaunchedEffect
                viewModel.consumeDeepLink()
                if (matched != null) {
                    navController.navigate(
                        Routes.terminalRoute(matched.hostId, matched.sessionId, matched.runtimeId),
                    ) {
                        launchSingleTop = true
                    }
                } else {
                    scope.launch { snackbarHostState.showSnackbar("This CLI session is no longer available.") }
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
                    onChat = { host, id ->
                        navController.navigate(
                            if (id.isEmpty()) Routes.NEW_CHAT else "chat/${Uri.encode(host)}/$id",
                        ) { launchSingleTop = true }
                    },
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
                        navController.navigate(Routes.PAIR) {
                            launchSingleTop = true
                        }
                    },
                )
            }

            composable(Routes.NEW_CHAT) {
                ChatScreen(viewModel, "", "") { navController.popBackStack() }
            }
            composable(Routes.CHAT) { entry ->
                ChatScreen(
                    viewModel,
                    entry.arguments?.getString("hostId").orEmpty(),
                    entry.arguments?.getString("chatId").orEmpty(),
                ) { navController.popBackStack() }
            }
            composable(
                route = Routes.TERMINAL,
                arguments = listOf(
                    navArgument("hostId") { type = NavType.StringType },
                    navArgument("sessionId") { type = NavType.StringType },
                    navArgument("runtimeId") { type = NavType.StringType },
                ),
            ) { entry ->
                val hostId = entry.arguments?.getString("hostId").orEmpty()
                val sessionId = entry.arguments?.getString("sessionId").orEmpty()
                val runtimeId = entry.arguments?.getString("runtimeId").orEmpty()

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
                        navController.navigate(Routes.PAIR) {
                            launchSingleTop = true
                        }
                    },
                    onBack = { navController.popBackStack() },
                )
            }

            composable(Routes.PAIR) {
                QrScannerScreen(
                    pendingGatewayUrl = pairingState.pending?.gatewayUrl,
                    isPairing = pairingState.isPairing,
                    errorMessage = pairingState.errorMessage,
                    onPreviewUri = viewModel::previewPairing,
                    onConfirmPairing = { deviceName ->
                        viewModel.confirmPairing(deviceName) {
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
