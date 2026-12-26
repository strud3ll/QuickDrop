package com.quickdrop.app.ui

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.quickdrop.app.network.FileTransferManager
import com.quickdrop.app.network.TransferProgress
import com.quickdrop.app.network.WifiBypassNetwork
import com.quickdrop.app.service.QuickDropService
import com.quickdrop.app.ui.theme.OneUiTheme
import com.quickdrop.app.ui.theme.QuickDropBlue
import kotlinx.coroutines.delay

/**
 * Samsung Share Sheet Activity (ACTION_SEND & ACTION_SEND_MULTIPLE for any MIME type).
 * Renders a compact One UI ModalBottomSheet that streams original files directly to PC
 * with live MB/s speed and auto-closes on completion.
 */
class ShareActivity : ComponentActivity() {

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val sharedUris = extractSharedUris(intent)
        val sharedText = if (sharedUris.isEmpty()) intent.getStringExtra(Intent.EXTRA_TEXT) else null

        setContent {
            OneUiTheme {
                ShareBottomSheet(
                    uris = sharedUris,
                    sharedText = sharedText,
                    onDone = { finish() }
                )
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun extractSharedUris(intent: Intent): List<Uri> {
        return when (intent.action) {
            Intent.ACTION_SEND -> {
                val uri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }
                listOfNotNull(uri)
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val list = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                }
                list ?: emptyList()
            }
            else -> emptyList()
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ShareBottomSheet(
    uris: List<Uri>,
    sharedText: String?,
    onDone: () -> Unit
) {
    val context = LocalContext.current
    val wifiBypass = remember { WifiBypassNetwork(context) }
    DisposableEffect(Unit) {
        wifiBypass.startMonitoring()
        onDispose { wifiBypass.stopMonitoring() }
    }

    var progress by remember { mutableStateOf<TransferProgress?>(null) }
    var completedCount by remember { mutableStateOf<Int?>(null) }
    var errorMsg by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(Unit) {
        if (uris.isNotEmpty()) {
            val res = FileTransferManager.uploadFiles(context, wifiBypass, uris) { p ->
                progress = p
            }
            res.onSuccess { count ->
                completedCount = count
                delay(1100)
                onDone()
            }.onFailure { err ->
                errorMsg = err.message ?: "Не удалось отправить файлы"
            }
        } else if (!sharedText.isNullOrBlank()) {
            QuickDropService.sendClipboardTextToPc(context, sharedText)
            completedCount = 1
            delay(900)
            onDone()
        } else {
            errorMsg = "Нет данных для отправки"
        }
    }

    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    ModalBottomSheet(
        onDismissRequest = onDone,
        sheetState = sheetState,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        containerColor = MaterialTheme.colorScheme.surface
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 24.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Text(
                text = "QuickDrop",
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold
            )

            when {
                errorMsg != null -> {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Rounded.ErrorOutline, contentDescription = null, tint = MaterialTheme.colorScheme.error)
                        Spacer(Modifier.padding(horizontal = 6.dp))
                        Text(errorMsg!!, color = MaterialTheme.colorScheme.error)
                    }
                    TextButton(onClick = onDone, modifier = Modifier.align(Alignment.End)) {
                        Text("Закрыть")
                    }
                }

                completedCount != null -> {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = Color(0xFF22C55E))
                        Spacer(Modifier.padding(horizontal = 6.dp))
                        Text(
                            text = if (uris.isNotEmpty()) "Отправлено без сжатия: $completedCount" else "Отправлено в буфер ПК",
                            fontWeight = FontWeight.Medium
                        )
                    }
                }

                else -> {
                    val p = progress
                    if (p != null) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween
                        ) {
                            Text(
                                text = "${p.currentFileIndex}/${p.totalFiles} • ${p.currentFileName}",
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f)
                            )
                            Text(
                                text = String.format("%.1f МБ/с", p.speedMbps),
                                fontWeight = FontWeight.SemiBold,
                                color = QuickDropBlue
                            )
                        }
                        val frac = if (p.totalBytes > 0) (p.bytesSent.toFloat() / p.totalBytes.toFloat()).coerceIn(0f, 1f) else 0f
                        LinearProgressIndicator(
                            progress = { frac },
                            color = QuickDropBlue,
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                        )
                    } else {
                        Text(
                            text = "Подключение к ПК (обход VPN)...",
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        LinearProgressIndicator(
                            color = QuickDropBlue,
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                        )
                    }
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }
}
