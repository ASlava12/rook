import 'dart:io';
import 'package:flutter/material.dart';
import 'common.dart';
import 'mobile.dart';
import 'desktop.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const RookApp());
}

class RookApp extends StatelessWidget {
  const RookApp({super.key});
  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'Rook',
    debugShowCheckedModeBanner: false,
    theme: ThemeData(
      useMaterial3: true,
      brightness: Brightness.dark,
      scaffoldBackgroundColor: bg,
      colorScheme: ColorScheme.fromSeed(
        seedColor: mint,
        brightness: Brightness.dark,
        surface: panel,
        primary: mint,
      ),
      appBarTheme: const AppBarTheme(backgroundColor: bg),
      dividerColor: const Color(0xff2a373f),
      inputDecorationTheme: const InputDecorationTheme(
        hintStyle: TextStyle(color: dim),
        border: OutlineInputBorder(),
      ),
      snackBarTheme: const SnackBarThemeData(
        behavior: SnackBarBehavior.floating,
      ),
    ),
    builder: (context, child) =>
        Platform.isAndroid ? OwnerGate(child!) : child!,
    home: Platform.isAndroid ? const Mobile() : const Desktop(),
  );
}
