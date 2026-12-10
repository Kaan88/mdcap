mdcap for Windows 11 x64, build 22000 or later

Extract this ZIP into one folder. Keep mdcap.exe and mdcap-app.exe together
and start mdcap.exe to open the tray icon. The portable build does not add
itself to sign-in startup. Both executables include their Visual C++ runtime.

The capture library and local state live in %LOCALAPPDATA%\mdcap.
The optional hotkey table is %APPDATA%\mdcap\keys.txt. Copies exported
to Pictures or Videos are stored outside the library.

Finish any open capture or recording, close the editor and choose Quit
in the tray menu (or use mdcap.exe --quit). If you took over the Windows
keys, use the tray menu to give them back before quitting, or run
mdcap.exe --restore after quitting. Sign out and back in to apply the
restored keys if Explorer is still using the old settings.

On Windows N, install the Media Feature Pack to record and play videos.
