// Material 3 design tokens for the nativ64 launcher.
//
// A proper MD3 dark scheme: a single primary in tonal steps, Surface Containers that lift
// above the deepest background, no neon and no gradient glows. Cards stay dense matte
// surfaces; only the app bar and the navigation rail are translucent (frosted glass).
//
// The palette follows Material 3's tonal role system: one primary colour expressed in
// tonal steps (0-100), surface roles for the layers, and on-surface text roles. There is
// no "sunset neon" — accents are the primary and a secondary, read on their containers.

import 'package:flutter/material.dart';

class LauncherScheme {
  LauncherScheme._();

  // The deepest tone: the window and page background. Nearly black, one step above pure.
  static const Color surface = Color(0xFF131218);
  // Translucent layers for the app bar and the navigation rail (frosted glass).
  static const Color surfaceVariant = Color(0xFF1C1A24);
  // Surface Container (low) — the matte card.
  static const Color containerLow = Color(0xFF1E1C26);
  // Surface Container (medium) — inputs, hovered rows, secondary controls.
  static const Color containerMedium = Color(0xFF27242F);
  // Surface Container (high) — fields, selected rows, the primary action's container.
  static const Color containerHigh = Color(0xFF322E3C);
  // Surface Container (highest) — the most elevated surface, e.g. dialogs.
  static const Color containerHighest = Color(0xFF3D3946);

  // The outline: hairline borders on the containers.
  static const Color outline = Color(0xFF4A4554);
  static const Color outlineVariant = Color(0xFF36323F);

  // Text: on-surface (the default) and on-surface-variant (secondary).
  static const Color onSurface = Color(0xFFE8E3EE);
  static const Color onSurfaceVariant = Color(0xFFB8B0C4);
  static const Color onSurfaceDisabled = Color(0xFF7C7589);

  // Primary: one restrained tonal colour. In MD3 the primary is read on its containers;
  // on dark schemes the primary is a lighter tone and the container is a darker one.
  static const Color primary = Color(0xFFB8AEE0);
  static const Color onPrimary = Color(0xFF2A2340);
  static const Color primaryContainer = Color(0xFF423A63);
  static const Color onPrimaryContainer = Color(0xFFE5DDF8);

  // Secondary: a muted companion, used for the second accent in the navigation.
  static const Color secondary = Color(0xFFC9BFC2);
  static const Color onSecondary = Color(0xFF2B2630);
  static const Color secondaryContainer = Color(0xFF423C48);
  static const Color onSecondaryContainer = Color(0xFFE8E2EC);

  // Tertiary: used sparingly for the state pills (running / busy).
  static const Color tertiary = Color(0xFF9CC7C0);
  static const Color onTertiary = Color(0xFF06262A);
  static const Color tertiaryContainer = Color(0xFF22383A);
  static const Color onTertiaryContainer = Color(0xFF9CC7C0);

  // Error / danger.
  static const Color error = Color(0xFFFFB4AB);
  static const Color onError = Color(0xFF2A1215);
  static const Color errorContainer = Color(0xFF5C1A18);
  static const Color onErrorContainer = Color(0xFFF2B4AB);

  // The state pills: stopped, running, busy. Read on their container, not as glows.
  static const Color stateStopped = Color(0xFF5A5566);
  static const Color onStateStopped = Color(0xFFE8E3EE);
  static const Color stateRunning = Color(0xFF22383A);
  static const Color onStateRunning = Color(0xFF9CC7C0);
  static const Color stateBusy = Color(0xFF4A3D14);
  static const Color onStateBusy = Color(0xFFE8C98A);

  // Radii (px). MD3 shape tokens: large 28 for the biggest surfaces, 16 and 12 for
  // nested controls, and a full-rounded capsule for the primary action and pills.
  static const double radiusLarge = 28;
  static const double radiusMedium = 16;
  static const double radiusSmall = 12;
  static const double radiusFull = 999;

  // Elevation: in MD3 a surface's elevation is shown by its tone, not a drop shadow alone.
  static const List<BoxShadow> elevated = <BoxShadow>[
    BoxShadow(color: Color(0x33000000), blurRadius: 8, offset: Offset(0, 2)),
  ];
  static const List<BoxShadow> raised = <BoxShadow>[
    BoxShadow(color: Color(0x44000000), blurRadius: 12, offset: Offset(0, 4)),
  ];

  static ThemeData dark() {
    final ColorScheme scheme = ColorScheme.dark(
      primary: primary,
      onPrimary: onPrimary,
      primaryContainer: primaryContainer,
      onPrimaryContainer: onPrimaryContainer,
      secondary: secondary,
      onSecondary: onSecondary,
      secondaryContainer: secondaryContainer,
      onSecondaryContainer: onSecondaryContainer,
      tertiary: tertiary,
      onTertiary: onTertiary,
      tertiaryContainer: tertiaryContainer,
      onTertiaryContainer: onTertiaryContainer,
      error: error,
      onError: onError,
      errorContainer: errorContainer,
      onErrorContainer: onErrorContainer,
      surface: surface,
      onSurface: onSurface,
      surfaceVariant: surfaceVariant,
      onSurfaceVariant: onSurfaceVariant,
      outline: outline,
      outlineVariant: outlineVariant,
      brightness: Brightness.dark,
    );

    return ThemeData(
      useMaterial3: true,
      colorScheme: scheme,
      scaffoldBackgroundColor: surface,
      splashFactory: NoSplash.splashFactory,
      visualDensity: VisualDensity.standard,
      cardTheme: CardThemeData(
        color: containerLow,
        elevation: 0,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(radiusLarge),
          side: const BorderSide(color: outlineVariant),
        ),
        margin: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      ),
      filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
          backgroundColor: primaryContainer,
          foregroundColor: onPrimaryContainer,
          minimumSize: const Size(150, 48),
          padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 14),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(radiusFull)),
          textStyle: const TextStyle(fontWeight: w700, fontSize: 14),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
          foregroundColor: onSurface,
          side: const BorderSide(color: outline),
          minimumSize: const Size(120, 44),
          padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 12),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(radiusFull)),
          textStyle: const TextStyle(fontWeight: w700, fontSize: 13),
        ),
      ),
      textButtonTheme: TextButtonThemeData(
        style: TextButton.styleFrom(
          foregroundColor: primary,
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(radiusFull)),
        ),
      ),
      switchTheme: SwitchThemeData(
        thumbColor: WidgetStateProperty.resolveWith<Color>((states) {
          return states.contains(WidgetState.selected) ? primary : onSurfaceVariant;
        }),
        trackColor: WidgetStateProperty.resolveWith<Color>((states) {
          return states.contains(WidgetState.selected)
              ? primaryContainer
              : outlineVariant;
        }),
        trackOutlineColor: WidgetStateProperty.resolveWith<Color>((states) {
          return states.contains(WidgetState.selected) ? primary : outline;
        }),
        trackHeight: 24,
        thumbHeight: 20,
        thumbShape: const RoundedRectangleBorder(
          borderRadius: BorderRadius.horizontal(right: 12),
        ),
      ),
      sliderTheme: SliderThemeData(
        activeTrackColor: primary,
        inactiveTrackColor: outlineVariant,
        thumbColor: onPrimary,
        thumbShape: const RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
        ),
        trackHeight: 4,
        overlappingTrackColor: containerHigh,
      ),
      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: containerMedium,
        contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(radiusSmall),
          borderSide: const BorderSide(color: outline),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(radiusSmall),
          borderSide: const BorderSide(color: outline),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(radiusSmall),
          borderSide: const BorderSide(color: primary, width: 2),
        ),
        labelStyle: const TextStyle(color: onSurfaceVariant),
        hintStyle: const TextStyle(color: onSurfaceDisabled),
      ),
      dividerTheme: const DividerThemeData(
        color: outlineVariant,
        thickness: 1,
        space: 1,
      ),
      listTileTheme: ListTileThemeData(
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(radiusMedium),
        ),
      ),
      navigationBarTheme: NavigationBarThemeData(
        backgroundColor: const Color(0xCC1C1A24),
        indicatorColor: primaryContainer,
        indicatorShape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(radiusFull),
        ),
        labelBehavior: NavigationDestinationLabelBehavior.alwaysShow,
        height: 64,
      ),
      appBarTheme: AppBarTheme(
        backgroundColor: const Color(0xCC1C1A24),
        surfaceTintColor: Colors.transparent,
        foregroundColor: onSurface,
        elevation: 0,
        centerTitle: true,
        titleTextStyle: const TextStyle(
          color: onSurfaceVariant,
          fontWeight: w600,
          fontSize: 13,
          letterSpacing: 0.4,
        ),
      ),
    );
  }
}
