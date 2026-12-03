import 'package:material_ui/material_ui.dart';

import 'src/app.dart';
import 'src/registry.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  final registry = await VaultRegistry.load();
  runApp(MavinatorApp(registry: registry));
}
