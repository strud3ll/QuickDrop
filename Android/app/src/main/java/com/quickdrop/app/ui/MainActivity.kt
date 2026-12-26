package com.quickdrop.app.ui

import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.text.TextUtils
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.BatteryChargingFull
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PhotoLibrary
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material.icons.rounded.SystemUpdate
import androidx.compose.material.icons.rounded.UploadFile
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import com.quickdrop.app.BuildConfig
import com.quickdrop.app.data.HistoryItem
import com.quickdrop.app.data.LinkMode
import com.quickdrop.app.data.PairedPc
import com.quickdrop.app.data.QuickDropPrefs
import com.quickdrop.app.data.QuickDropState
import com.quickdrop.app.network.AppUpdater
import com.quickdrop.app.network.DiscoveredPc
import com.quickdrop.app.network.FileTransferManager
import com.quickdrop.app.network.PcDiscovery
import com.quickdrop.app.network.UpdateCheckResult
import com.quickdrop.app.network.UpdateInfo
import com.quickdrop.app.network.WifiBypassNetwork
import com.quickdrop.app.service.QuickDropAccessibilityService
import com.quickdrop.app.service.QuickDropService
import com.quickdrop.app.ui.theme.OneUiTheme
import com.quickdrop.app.ui.theme.QuickDropBlue
import com.quickdrop.app.ui.theme.QuickDropCyan
import kotlinx.coroutines.launch
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        QuickDropState.loadHistory(this)

        val toRequest = mutableListOf<String>()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                toRequest.add(Manifest.permission.POST_NOTIFICATIONS)
            }
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.READ_MEDIA_IMAGES)
                != PackageManager.PERMISSION_GRANTED
            ) {
                toRequest.add(Manifest.permission.READ_MEDIA_IMAGES)
            }
        } else {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.READ_EXTERNAL_STORAGE)
                != PackageManager.PERMISSION_GRANTED
            ) {
                toRequest.add(Manifest.permission.READ_EXTERNAL_STORAGE)
            }
        }
        if (toRequest.isNotEmpty()) {
            requestPermissions(toRequest.toTypedArray(), 101)
        }

        val prefs = QuickDropPrefs(this)
        if (prefs.getPairedPc() != null && !prefs.isSyncPaused) {
            QuickDropService.start(this)
        }

        setContent {
            OneUiTheme {
                QuickDropMainScreen()
            }
        }
    }
}

private fun isAccessibilityEnabled(context: Context): Boolean {
    val expected = ComponentName(context, QuickDropAccessibilityService::class.java).flattenToString()
    val enabled = Settings.Secure.getString(
        context.contentResolver,
        Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES
    ) ?: return false
    val splitter = TextUtils.SimpleStringSplitter(':')
    splitter.setString(enabled)
    while (splitter.hasNext()) {
        if (splitter.next().equals(expected, ignoreCase = true)) return true
    }
    return false
}

private fun isIgnoringBatteryOptimizations(context: Context): Boolean {
    val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
    return pm.isIgnoringBatteryOptimizations(context.packageName)
}

@Composable
fun QuickDropMainScreen() {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val prefs = remember { QuickDropPrefs(context) }
    val wifiBypass = remember { WifiBypassNetwork(context) }

    DisposableEffect(Unit) {
        wifiBypass.startMonitoring()
        onDispose { wifiBypass.stopMonitoring() }
    }

    var pairedPc by remember { mutableStateOf<PairedPc?>(prefs.getPairedPc()) }
    var autoClipboard by remember { mutableStateOf(prefs.autoClipboard) }
    var autoHotspot by remember { mutableStateOf(prefs.autoHotspot) }
    var isPaused by remember { mutableStateOf(prefs.isSyncPaused) }
    var vpnHintDismissed by remember { mutableStateOf(prefs.vpnHintDismissed) }
    var vpnActive by remember { mutableStateOf(wifiBypass.isThirdPartyVpnActive()) }
    var accessibilityOn by remember { mutableStateOf(isAccessibilityEnabled(context)) }
    var batteryExempt by remember { mutableStateOf(isIgnoringBatteryOptimizations(context)) }

    val linkMode by QuickDropState.linkMode.collectAsState()
    val history by QuickDropState.history.collectAsState()

    var discoveredPcs by remember { mutableStateOf<List<DiscoveredPc>>(emptyList()) }
    var scanning by remember { mutableStateOf(false) }
    var selectedPc by remember { mutableStateOf<DiscoveredPc?>(null) }
    var pinInput by remember { mutableStateOf("") }
    var pairingError by remember { mutableStateOf<String?>(null) }
    var pairingBusy by remember { mutableStateOf(false) }
    var uploadingStatus by remember { mutableStateOf<String?>(null) }
    var updateBusy by remember { mutableStateOf(false) }
    var updateProgress by remember { mutableStateOf<Int?>(null) }
    var updateMessage by remember { mutableStateOf<String?>(null) }
    var pendingUpdateInfo by remember { mutableStateOf<UpdateInfo?>(null) }
    var showTransferredFiles by remember { mutableStateOf(false) }

    pendingUpdateInfo?.let { info ->
        AlertDialog(
            onDismissRequest = { pendingUpdateInfo = null },
            shape = RoundedCornerShape(24.dp),
            title = { Text("Доступно обновление v${info.remoteVersionName}") },
            text = { Text(info.releaseNotes) },
            confirmButton = {
                TextButton(
                    onClick = {
                        pendingUpdateInfo = null
                        scope.launch {
                            updateBusy = true
                            updateProgress = 0
                            updateMessage = "Загрузка QuickDrop v${info.remoteVersionName}..."
                            val dl = AppUpdater.downloadAndInstallApk(context, info) { pct ->
                                updateProgress = pct
                            }
                            dl.onSuccess {
                                updateMessage = "Обновление загружено — подтвердите установку."
                            }.onFailure { err ->
                                updateMessage = err.message ?: "Ошибка загрузки обновления"
                            }
                            updateProgress = null
                            updateBusy = false
                        }
                    }
                ) {
                    Text("Обновить", fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingUpdateInfo = null }) {
                    Text("Позже")
                }
            }
        )
    }

    if (showTransferredFiles) {
        TransferredFilesScreen(
            history = history,
            onClearHistory = { QuickDropState.clearHistory(context) },
            onBack = { showTransferredFiles = false }
        )
        return
    }

    val filePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments()
    ) { uris: List<Uri> ->
        if (uris.isNotEmpty()) {
            scope.launch {
                uploadingStatus = "Отправка ${uris.size} файл(ов)..."
                FileTransferManager.uploadFiles(context, wifiBypass, uris) { p ->
                    uploadingStatus = "${p.currentFileName} • ${String.format("%.1f МБ/с", p.speedMbps)}"
                }
                uploadingStatus = null
            }
        }
    }

    fun scanForPcs() {
        scope.launch {
            scanning = true
            vpnActive = wifiBypass.isThirdPartyVpnActive()
            val list = PcDiscovery.discoverNearbyPcs(context, wifiBypass)
            discoveredPcs = list
            if (selectedPc == null && list.size == 1) {
                selectedPc = list.first()
            }
            scanning = false
        }
    }

    LaunchedEffect(pairedPc) {
        accessibilityOn = isAccessibilityEnabled(context)
        batteryExempt = isIgnoringBatteryOptimizations(context)
        vpnActive = wifiBypass.isThirdPartyVpnActive()
        if (pairedPc == null) {
            scanForPcs()
        }
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp)
        ) {
            // Samsung One UI Large Header
            item {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 8.dp, bottom = 6.dp, start = 4.dp, end = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(14.dp))
                                .background(
                                    Brush.linearGradient(listOf(QuickDropBlue, QuickDropCyan))
                                ),
                            contentAlignment = Alignment.Center
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.SwapHoriz,
                                contentDescription = null,
                                tint = Color.White,
                                modifier = Modifier.size(26.dp)
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Column {
                            Text(
                                text = "QuickDrop",
                                fontSize = 28.sp,
                                fontWeight = FontWeight.Bold,
                                color = MaterialTheme.colorScheme.onBackground
                            )
                            Text(
                                text = "One UI ↔ Windows 11",
                                fontSize = 13.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                    }

                    if (pairedPc != null) {
                        IconButton(
                            onClick = {
                                val nextPaused = !isPaused
                                isPaused = nextPaused
                                QuickDropService.setPaused(context, nextPaused)
                            }
                        ) {
                            Icon(
                                imageVector = if (isPaused) Icons.Rounded.PlayArrow else Icons.Rounded.Pause,
                                contentDescription = "Пауза",
                                tint = MaterialTheme.colorScheme.primary
                            )
                        }
                    }
                }
            }

            // Unobtrusive VPN Split Tunneling hint when third-party VPN is active
            if (vpnActive && !vpnHintDismissed) {
                item {
                    Card(
                        shape = RoundedCornerShape(24.dp),
                        colors = CardDefaults.cardColors(
                            containerColor = MaterialTheme.colorScheme.surfaceVariant
                        )
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(16.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Shield,
                                contentDescription = null,
                                tint = QuickDropCyan
                            )
                            Spacer(Modifier.width(12.dp))
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "Активен сторонний VPN",
                                    fontWeight = FontWeight.SemiBold,
                                    fontSize = 14.sp
                                )
                                Text(
                                    text = "QuickDrop обходит VPN по Wi-Fi автоматически. Для максимальной стабильности добавьте com.quickdrop.app в Split Tunneling.",
                                    fontSize = 12.sp,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            TextButton(onClick = {
                                vpnHintDismissed = true
                                prefs.vpnHintDismissed = true
                            }) {
                                Text("ОК")
                            }
                        }
                    }
                }
            }

            // Pairing screen OR Connected PC Status card (Zero-Config: NO IP input fields!)
            if (pairedPc == null) {
                item {
                    Card(
                        shape = RoundedCornerShape(24.dp),
                        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(20.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween
                            ) {
                                Text(
                                    text = "Привязка к ПК",
                                    fontSize = 20.sp,
                                    fontWeight = FontWeight.Bold
                                )
                                IconButton(onClick = { scanForPcs() }, enabled = !scanning) {
                                    if (scanning) {
                                        CircularProgressIndicator(modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
                                    } else {
                                        Icon(Icons.Rounded.Refresh, contentDescription = "Обновить")
                                    }
                                }
                            }

                            Text(
                                text = "Запустите QuickDrop на компьютере в той же Wi-Fi сети — ПК появится ниже автоматически.",
                                fontSize = 13.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )

                            if (discoveredPcs.isEmpty() && !scanning) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(16.dp))
                                        .background(MaterialTheme.colorScheme.surfaceVariant)
                                        .padding(16.dp),
                                    contentAlignment = Alignment.Center
                                ) {
                                    Text(
                                        text = "ПК пока не найден. Нажмите «Обновить» выше.",
                                        fontSize = 13.sp,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant
                                    )
                                }
                            } else {
                                discoveredPcs.forEach { pc ->
                                    val isSelected = selectedPc?.deviceId == pc.deviceId
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clip(RoundedCornerShape(16.dp))
                                            .background(
                                                if (isSelected) QuickDropBlue.copy(alpha = 0.16f)
                                                else MaterialTheme.colorScheme.surfaceVariant
                                            )
                                            .clickable { selectedPc = pc }
                                            .padding(14.dp),
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.Computer,
                                            contentDescription = null,
                                            tint = if (isSelected) QuickDropBlue else MaterialTheme.colorScheme.onSurface
                                        )
                                        Spacer(Modifier.width(12.dp))
                                        Column(modifier = Modifier.weight(1f)) {
                                            Text(pc.name, fontWeight = FontWeight.SemiBold)
                                            Text(
                                                text = if (pc.tsIp != null) "Wi-Fi + резерв Tailscale" else "Найден по Wi-Fi",
                                                fontSize = 12.sp,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant
                                            )
                                        }
                                        if (isSelected) {
                                            Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = QuickDropBlue)
                                        }
                                    }
                                }
                            }

                            if (selectedPc != null) {
                                OutlinedTextField(
                                    value = pinInput,
                                    onValueChange = { if (it.length <= 6) pinInput = it.filter(Char::isDigit) },
                                    label = { Text("6-значный PIN с экрана ПК") },
                                    singleLine = true,
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    shape = RoundedCornerShape(16.dp),
                                    modifier = Modifier.fillMaxWidth()
                                )
                                pairingError?.let {
                                    Text(it, color = MaterialTheme.colorScheme.error, fontSize = 13.sp)
                                }
                                Button(
                                    onClick = {
                                        val target = selectedPc ?: return@Button
                                        scope.launch {
                                            pairingBusy = true
                                            pairingError = null
                                            val res = PcDiscovery.pairWithPc(context, wifiBypass, target, pinInput)
                                            pairingBusy = false
                                            res.onSuccess { paired ->
                                                pairedPc = paired
                                                QuickDropService.start(context)
                                            }.onFailure { err ->
                                                pairingError = err.message ?: "Ошибка привязки"
                                            }
                                        }
                                    },
                                    enabled = pinInput.length == 6 && !pairingBusy,
                                    shape = RoundedCornerShape(18.dp),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(50.dp)
                                ) {
                                    Text(if (pairingBusy) "Подключение..." else "Связать устройства")
                                }
                            }
                        }
                    }
                }
            } else {
                // Connected PC Status Card
                item {
                    val pc = pairedPc!!
                    val (statusLabel, statusColor) = when {
                        isPaused -> "Синхронизация на паузе" to Color(0xFF9CA3AF)
                        linkMode == LinkMode.WIFI -> "Подключено • Wi-Fi (прямой канал)" to Color(0xFF22C55E)
                        linkMode == LinkMode.TAILSCALE -> "Подключено • Tailscale" to QuickDropCyan
                        else -> "Поиск ПК в сети..." to Color(0xFFF59E0B)
                    }

                    Card(
                        shape = RoundedCornerShape(24.dp),
                        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(20.dp),
                            verticalArrangement = Arrangement.spacedBy(14.dp)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(12.dp)
                                        .clip(CircleShape)
                                        .background(statusColor)
                                )
                                Spacer(Modifier.width(10.dp))
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(pc.pcName, fontSize = 18.sp, fontWeight = FontWeight.Bold)
                                    Text(statusLabel, fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                                IconButton(onClick = {
                                    prefs.unpair()
                                    pairedPc = null
                                    QuickDropService.setPaused(context, true)
                                }) {
                                    Icon(
                                        Icons.Rounded.DeleteOutline,
                                        contentDescription = "Отвязать ПК",
                                        tint = MaterialTheme.colorScheme.onSurfaceVariant
                                    )
                                }
                            }

                            Button(
                                onClick = { filePicker.launch(arrayOf("*/*")) },
                                enabled = uploadingStatus == null,
                                shape = RoundedCornerShape(18.dp),
                                colors = ButtonDefaults.buttonColors(containerColor = QuickDropBlue),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(52.dp)
                            ) {
                                Icon(Icons.Rounded.UploadFile, contentDescription = null)
                                Spacer(Modifier.width(8.dp))
                                Text(uploadingStatus ?: "Отправить фото, видео или файлы")
                            }
                        }
                    }
                }
            }

            // One UI Controls Card: Auto-Clipboard & Battery Exemption
            item {
                Card(
                    shape = RoundedCornerShape(24.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(20.dp),
                        verticalArrangement = Arrangement.spacedBy(16.dp)
                    ) {
                        Text(
                            text = "Интеграция Samsung One UI",
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold
                        )

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(Icons.Rounded.ContentCopy, contentDescription = null, tint = QuickDropBlue)
                            Spacer(Modifier.width(12.dp))
                            Column(modifier = Modifier.weight(1f)) {
                                Text("Авто-буфер обмена", fontWeight = FontWeight.Medium)
                                Text(
                                    text = "Двусторонняя синхронизация текста и картинок",
                                    fontSize = 12.sp,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            Switch(
                                checked = autoClipboard,
                                onCheckedChange = {
                                    autoClipboard = it
                                    prefs.autoClipboard = it
                                }
                            )
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(Icons.Rounded.Wifi, contentDescription = null, tint = QuickDropCyan)
                            Spacer(Modifier.width(12.dp))
                            Column(modifier = Modifier.weight(1f)) {
                                Text("Авто-хотспот для файлов > 100 МБ", fontWeight = FontWeight.Medium)
                                Text(
                                    text = "Прямой канал 5 ГГц с ПК для тяжёлых файлов",
                                    fontSize = 12.sp,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            Switch(
                                checked = autoHotspot,
                                onCheckedChange = {
                                    autoHotspot = it
                                    prefs.autoHotspot = it
                                }
                            )
                        }

                        if (!accessibilityOn) {
                            FilledTonalButton(
                                onClick = {
                                    context.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
                                },
                                shape = RoundedCornerShape(16.dp),
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Text("Включить службу авто-буфера в настройках Samsung")
                            }
                        }

                        if (!batteryExempt) {
                            FilledTonalButton(
                                onClick = {
                                    val intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                                        data = Uri.parse("package:${context.packageName}")
                                    }
                                    context.startActivity(intent)
                                },
                                shape = RoundedCornerShape(16.dp),
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Icon(Icons.Rounded.BatteryChargingFull, contentDescription = null)
                                Spacer(Modifier.width(8.dp))
                                Text("Защита от усыпления батареи One UI")
                            }
                        }
                    }
                }
            }

            // Clickable One UI Card-Button to open separate "Переданные файлы" screen
            item {
                Card(
                    shape = RoundedCornerShape(24.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(24.dp))
                        .clickable { showTransferredFiles = true }
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp, vertical = 18.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(
                            modifier = Modifier
                                .size(40.dp)
                                .clip(RoundedCornerShape(12.dp))
                                .background(QuickDropBlue.copy(alpha = 0.14f)),
                            contentAlignment = Alignment.Center
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.FolderOpen,
                                contentDescription = null,
                                tint = QuickDropBlue,
                                modifier = Modifier.size(22.dp)
                            )
                        }
                        Spacer(Modifier.width(14.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "Переданные файлы",
                                fontSize = 16.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                            Text(
                                text = if (history.isEmpty()) "Фото и файлы" else "Всего элементов: ${history.size}",
                                fontSize = 13.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                        Icon(
                            imageVector = Icons.Rounded.ChevronRight,
                            contentDescription = "Открыть",
                            tint = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }

            // About & Built-in Google Drive Updater Card (Samsung One UI 24.dp)
            item {
                Card(
                    shape = RoundedCornerShape(24.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(20.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween
                        ) {
                            Column {
                                Text(
                                    text = "О приложении",
                                    fontSize = 16.sp,
                                    fontWeight = FontWeight.SemiBold
                                )
                                Text(
                                    text = "QuickDrop v${BuildConfig.VERSION_NAME}",
                                    fontSize = 13.sp,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant
                                )
                            }
                            Icon(
                                imageVector = Icons.Rounded.SystemUpdate,
                                contentDescription = null,
                                tint = QuickDropBlue
                            )
                        }

                        updateMessage?.let { msg ->
                            Text(
                                text = msg,
                                fontSize = 13.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }

                        updateProgress?.let { pct ->
                            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                LinearProgressIndicator(
                                    progress = { pct / 100f },
                                    color = QuickDropBlue,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(6.dp)
                                )
                                Text(
                                    text = "Загрузка обновления: $pct%",
                                    fontSize = 12.sp,
                                    color = QuickDropBlue,
                                    fontWeight = FontWeight.Medium
                                )
                            }
                        }

                        FilledTonalButton(
                            onClick = {
                                scope.launch {
                                    updateBusy = true
                                    updateProgress = null
                                    updateMessage = "Проверка обновлений на GitHub..."
                                    when (val res = AppUpdater.checkForUpdate()) {
                                        is UpdateCheckResult.UpToDate -> {
                                            updateMessage = "У вас установлена последняя версия (v${BuildConfig.VERSION_NAME})"
                                        }
                                        is UpdateCheckResult.Error -> {
                                            updateMessage = res.message
                                        }
                                        is UpdateCheckResult.Available -> {
                                            updateMessage = "Доступна версия v${res.info.remoteVersionName}"
                                            pendingUpdateInfo = res.info
                                        }
                                    }
                                    updateBusy = false
                                }
                            },
                            enabled = !updateBusy,
                            shape = RoundedCornerShape(16.dp),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text(if (updateBusy) "Проверка..." else "Проверить обновления")
                        }

                        TextButton(
                            onClick = {
                                val intent = Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS).apply {
                                    putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
                                    putExtra(Settings.EXTRA_CHANNEL_ID, QuickDropService.CHANNEL_SILENT_SERVICE)
                                }
                                context.startActivity(intent)
                            },
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text(
                                text = "Скрыть системную плашку сервиса",
                                fontSize = 13.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun isPhotoFileName(name: String): Boolean {
    val lower = name.lowercase()
    return lower.endsWith(".jpg") ||
        lower.endsWith(".jpeg") ||
        lower.endsWith(".png") ||
        lower.endsWith(".webp") ||
        lower.endsWith(".heic") ||
        lower.endsWith(".heif") ||
        lower.endsWith(".gif") ||
        lower.endsWith(".bmp") ||
        lower.endsWith(".dng") ||
        lower.contains("screenshot") ||
        lower.contains("скриншот")
}

@Composable
private fun TransferredFilesScreen(
    history: List<HistoryItem>,
    onClearHistory: () -> Unit,
    onBack: () -> Unit
) {
    BackHandler { onBack() }

    var selectedTab by remember { mutableStateOf(0) } // 0 = Фото, 1 = Файлы
    var showClearDialog by remember { mutableStateOf(false) }
    val photos = remember(history) { history.filter { isPhotoFileName(it.title) } }
    val otherFiles = remember(history) { history.filterNot { isPhotoFileName(it.title) } }
    val activeList = if (selectedTab == 0) photos else otherFiles

    if (showClearDialog) {
        AlertDialog(
            onDismissRequest = { showClearDialog = false },
            shape = RoundedCornerShape(24.dp),
            title = { Text("Очистить историю передач?") },
            text = {
                Text("Сами файлы в памяти телефона и на ПК останутся на месте.")
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        showClearDialog = false
                        onClearHistory()
                    }
                ) {
                    Text("Очистить", color = MaterialTheme.colorScheme.error, fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { showClearDialog = false }) {
                    Text("Отмена")
                }
            }
        )
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .padding(horizontal = 16.dp)
        ) {
            // One UI Top Bar with Back Button and Clear History Action
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 12.dp, bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                IconButton(onClick = onBack) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "Назад",
                        tint = MaterialTheme.colorScheme.onBackground
                    )
                }
                Spacer(Modifier.width(6.dp))
                Text(
                    text = "Переданные файлы",
                    fontSize = 22.sp,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onBackground,
                    modifier = Modifier.weight(1f)
                )
                if (history.isNotEmpty()) {
                    IconButton(onClick = { showClearDialog = true }) {
                        Icon(
                            imageVector = Icons.Rounded.DeleteOutline,
                            contentDescription = "Очистить историю",
                            tint = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }

            // One UI Two-Tab Segmented Switcher: "Фото" | "Файлы"
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(20.dp))
                    .background(MaterialTheme.colorScheme.surface)
                    .padding(4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                listOf(
                    Triple(0, "Фото", photos.size),
                    Triple(1, "Файлы", otherFiles.size)
                ).forEach { (index, label, count) ->
                    val selected = selectedTab == index
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(16.dp))
                            .background(if (selected) QuickDropBlue else Color.Transparent)
                            .clickable { selectedTab = index }
                            .padding(vertical = 12.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = if (count > 0) "$label ($count)" else label,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (selected) Color.White else MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }

            Spacer(Modifier.height(14.dp))

            if (activeList.isEmpty()) {
                Card(
                    shape = RoundedCornerShape(24.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(28.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Icon(
                            imageVector = if (selectedTab == 0) Icons.Rounded.PhotoLibrary else Icons.Rounded.FolderOpen,
                            contentDescription = null,
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.size(32.dp)
                        )
                        Text(
                            text = if (selectedTab == 0) "Переданных фото пока нет" else "Переданных файлов пока нет",
                            fontSize = 14.sp,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            } else {
                LazyColumn(
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                    contentPadding = PaddingValues(bottom = 20.dp)
                ) {
                    items(activeList, key = { it.id }) { item ->
                        HistoryCard(item)
                    }
                }
            }
        }
    }
}

@Composable
private fun HistoryCard(item: HistoryItem) {
    val timeStr = remember(item.timestampMs) {
        SimpleDateFormat("HH:mm", Locale.getDefault()).format(Date(item.timestampMs))
    }
    val icon = when (item.kind) {
        "file_up" -> Icons.Rounded.UploadFile
        "file_down" -> Icons.Rounded.Download
        "clip_up", "clip_down" -> Icons.Rounded.ContentCopy
        else -> Icons.Rounded.Wifi
    }

    Card(
        shape = RoundedCornerShape(20.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Box(
                modifier = Modifier
                    .size(40.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .background(QuickDropBlue.copy(alpha = 0.14f)),
                contentAlignment = Alignment.Center
            ) {
                Icon(icon, contentDescription = null, tint = QuickDropBlue, modifier = Modifier.size(20.dp))
            }
            Spacer(Modifier.width(12.dp))
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp)
            ) {
                Text(
                    text = item.title,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Text(
                    text = item.subtitle,
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
                if (!item.speedRoute.isNullOrBlank()) {
                    Text(
                        text = item.speedRoute,
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = QuickDropCyan
                    )
                }
            }
            Spacer(Modifier.width(8.dp))
            Text(
                text = timeStr,
                fontSize = 12.sp,
                color = MaterialTheme.colorScheme.onSurfaceVariant
            )
        }
    }
}
