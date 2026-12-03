import 'dart:ui' show AppExitResponse;

import 'package:material_ui/material_ui.dart';

import 'host.dart';
import 'registry.dart';
import 'screens/home_screen.dart';

/// Um die ganze App, damit Tests Bildschirmfotos machen können.
final screenshotKey = GlobalKey();

class MavinatorApp extends StatefulWidget {
  const MavinatorApp({super.key, required this.registry});

  final VaultRegistry registry;

  @override
  State<MavinatorApp> createState() => _MavinatorAppState();
}

class _MavinatorAppState extends State<MavinatorApp> {
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
      onExitRequested: () async {
        await lockAll();
        return AppExitResponse.exit;
      },
      onDetach: () => lockAll(),
    );
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  ThemeData _theme(Brightness b) => ThemeData(
        colorScheme: ColorScheme.fromSeed(seedColor: const Color(0xFF1F6F5C), brightness: b),
        inputDecorationTheme: const InputDecorationTheme(border: OutlineInputBorder()),
      );

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'mavinator',
      debugShowCheckedModeBanner: false,
      theme: _theme(Brightness.light),
      darkTheme: _theme(Brightness.dark),
      localizationsDelegates: GlobalMaterialLocalizations.delegates,
      supportedLocales: const [Locale('de'), Locale('en')],
      locale: const Locale('de'),
      builder: (context, child) => RepaintBoundary(key: screenshotKey, child: child),
      home: HomeScreen(registry: widget.registry),
    );
  }
}
