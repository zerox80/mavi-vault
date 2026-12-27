/// File names in a vault can come from someone else, so they are not taken at face value.
library;

/// File types that can run a program when opened. On Windows, a double click is enough for most
/// of them; elsewhere it depends on what is installed (Java, Wine, …).
const _runnable = {
  // Programs, installers and packages
  'exe', 'com', 'scr', 'pif', 'cpl', 'dll', 'ocx', 'sys', 'xll', 'gadget', 'msi', 'msp', 'mst', 'msu', 'msix', //
  'msixbundle', 'appx', 'appxbundle', 'appinstaller', 'application', 'appref-ms', 'jar', 'jnlp', 'apk', 'appimage', //
  'run', 'bin', 'deb', 'rpm', 'flatpakref', 'snap', 'app', 'pkg', 'mpkg', 'dmg',
  // Scripts
  'bat', 'cmd', 'ps1', 'ps1xml', 'ps2', 'psm1', 'psd1', 'psc1', 'psc2', 'msh', 'vb', 'vbs', 'vbe', 'js', 'jse', 'ws', //
  'wsf', 'wsc', 'wsh', 'sct', 'hta', 'sh', 'bash', 'zsh', 'fish', 'csh', 'ksh', 'command', 'tool', 'workflow', //
  'scpt', 'applescript', 'py', 'pyc', 'pyo', 'pyw', 'pyz', 'pyzw', 'pl', 'rb', 'php', 'lua', 'tcl', 'ahk', 'au3',
  // Shortcuts, settings and help files that can start a program
  'lnk', 'url', 'website', 'webloc', 'desktop', 'scf', 'shb', 'shs', 'inf', 'ins', 'isp', 'reg', 'msc', 'job', 'chm', //
  'hlp', 'library-ms', 'search-ms', 'searchconnector-ms', 'settingcontent-ms', 'theme', 'themepack', 'deskthemepack', //
  'diagcab', 'diagcfg', 'diagpkg', 'rdp', 'wsb', 'xbap',
  // Disk images: Windows shows their contents without its usual warning for downloads
  'iso', 'img', 'vhd', 'vhdx',
};

/// Can opening a file with this name run a program?
bool canRunCode(String name) {
  final dot = name.lastIndexOf('.');
  if (dot < 0) return false;
  final ext = name.substring(dot + 1).trim().toLowerCase();
  // `.{…}`: Windows picks the program by this ID instead of by an extension.
  return ext.startsWith('{') || _runnable.contains(ext);
}

// Control characters, and those that reverse the text direction: with them, `Invoice<U+202E>fdp.exe`
// looks like `Invoiceexe.pdf`.
final _misleading = RegExp(r'[\u0000-\u001f\u007f-\u009f\u2028-\u202e\u2066-\u2069]');

/// [name] for display, with misleading characters made visible.
String visibleName(String name) => name.replaceAll(_misleading, '\ufffd');
