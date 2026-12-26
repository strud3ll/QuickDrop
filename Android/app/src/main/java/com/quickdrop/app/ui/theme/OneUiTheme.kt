package com.quickdrop.app.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

val QuickDropBlue = Color(0xFF2563EB)
val QuickDropCyan = Color(0xFF0EA5E9)

private val OneUiAmoledDark = darkColorScheme(
    primary = QuickDropBlue,
    onPrimary = Color.White,
    secondary = QuickDropCyan,
    onSecondary = Color.White,
    background = Color(0xFF000000),
    onBackground = Color(0xFFF5F7FA),
    surface = Color(0xFF17171A),
    onSurface = Color(0xFFF5F7FA),
    surfaceVariant = Color(0xFF232328),
    onSurfaceVariant = Color(0xFFA1A7B3),
    outline = Color(0xFF2E2E35)
)

private val OneUiLight = lightColorScheme(
    primary = QuickDropBlue,
    onPrimary = Color.White,
    secondary = QuickDropCyan,
    onSecondary = Color.White,
    background = Color(0xFFF2F4F8),
    onBackground = Color(0xFF111318),
    surface = Color(0xFFFFFFFF),
    onSurface = Color(0xFF111318),
    surfaceVariant = Color(0xFFE8ECF4),
    onSurfaceVariant = Color(0xFF5A6375),
    outline = Color(0xFFD6DCE8)
)

@Composable
fun OneUiTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit
) {
    MaterialTheme(
        colorScheme = if (darkTheme) OneUiAmoledDark else OneUiLight,
        content = content
    )
}
