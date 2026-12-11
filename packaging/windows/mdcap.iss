; Build from the repository root with ISCC.exe /DAppVersion=<version> packaging/windows/mdcap.iss.
#ifndef AppVersion
  #error Pass /DAppVersion from the workspace version
#endif
#ifndef ResidentExe
  #define ResidentExe "..\..\target\release\mdcap.exe"
#endif
#ifndef AppExe
  #define AppExe "..\..\target\release\mdcap-app.exe"
#endif
#define AppGuid "F4461865-8F2D-44DD-9603-B7F0EB28112D"

[Setup]
AppId={{{#AppGuid}}
AppName=mdcap
AppVersion={#AppVersion}
AppPublisher=Kaan88
AppPublisherURL=https://github.com/Kaan88/mdcap
VersionInfoVersion={#AppVersion}.0
VersionInfoTextVersion={#AppVersion}
VersionInfoProductTextVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\mdcap
DefaultGroupName=mdcap
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.22000
SetupIconFile=mdcap.ico
UninstallDisplayIcon={app}\mdcap.exe
CloseApplications=no
RestartApplications=no
SetupLogging=yes
OutputDir=..\..\target\installer
OutputBaseFilename=mdcap-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "startup"; Description: "Start mdcap when I sign in"

[Files]
Source: "{#ResidentExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\mdcap"; Filename: "{app}\mdcap.exe"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "mdcap"; ValueData: """{app}\mdcap.exe"""; Flags: uninsdeletevalue; Tasks: startup
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "mdcap"; Flags: deletevalue; Tasks: not startup

[Run]
Filename: "{app}\mdcap.exe"; Description: "Start mdcap"; Flags: nowait postinstall skipifsilent; Check: IsFirstInstall

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppGuid}}_is1';
  BusyMessage = 'mdcap is still running. Finish any capture, recording or recovery, close the editor, and quit mdcap in any other sign-in sessions. Then try again.';
  MediaWarning = 'Windows Media Foundation is missing. Screenshots are available. Install the Media Feature Pack in Windows Optional features to record or play recordings.';
var
  Updating, RestoredKeys: Boolean;
  LaunchGate: THandle;

function GetCurrentProcessId: Cardinal;
  external 'GetCurrentProcessId@kernel32.dll stdcall';
function ProcessIdToSessionId(ProcessId: Cardinal; var SessionId: Cardinal): Boolean;
  external 'ProcessIdToSessionId@kernel32.dll stdcall';
function CreateGateFile(Path: String; Access, Share: Cardinal; Security: LongWord;
  Creation, Flags: Cardinal; Template: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function RestartValue: String;
var
  Session: Cardinal;
begin
  if not ProcessIdToSessionId(GetCurrentProcessId, Session) then
    RaiseException('Could not identify the Windows session for mdcap restart.');
  Result := 'RestartAfterSetup-' + IntToStr(Session);
end;

function HoldLaunchGate: Boolean;
var
  DataRoot: String;
begin
  if LaunchGate <> 0 then
  begin
    Result := True;
    Exit;
  end;
  DataRoot := ExpandConstant('{localappdata}\mdcap');
  Result := False;
  if not ForceDirectories(DataRoot) then
    Exit;
  // OPEN_ALWAYS and no sharing. Both app executables keep shared handles for
  // their lifetime, so a launch racing the preflight makes Setup fail safely.
  LaunchGate := CreateGateFile(DataRoot + '\setup.lock', $C0000000, 0, 0, 4, $80, 0);
  Result := LaunchGate <> THandle(-1);
  if not Result then
    LaunchGate := 0;
end;

procedure ReleaseLaunchGate;
begin
  if LaunchGate <> 0 then
  begin
    CloseHandle(LaunchGate);
    LaunchGate := 0;
  end;
end;

function StopMdcap(Uninstalling: Boolean): String;
var
  Exe, Params: String;
  QuitCode: Integer;
begin
  Result := '';
  Params := '--quit --wait';
  if Uninstalling then
    Exe := ExpandConstant('{app}\mdcap.exe')
  else
  begin
    // Use the new binary's safe quit protocol even when an older build is running.
    if not FileExists(ExpandConstant('{tmp}\mdcap.exe')) then
      ExtractTemporaryFile('mdcap.exe');
    Exe := ExpandConstant('{tmp}\mdcap.exe');
    Params := Params + ' --setup-exe "' + ExpandConstant('{app}\mdcap.exe') + '"';
  end;
  if Exec(Exe, Params, '', SW_HIDE, ewWaitUntilTerminated, QuitCode) then
  begin
    Log('mdcap --quit --wait returned ' + IntToStr(QuitCode));
    if (QuitCode >= 10) and (QuitCode <= 12) then
    begin
      if not Uninstalling and not RegWriteStringValue(HKCU, 'Software\mdcap',
        RestartValue, ExpandConstant('{app}\mdcap.exe')) then
      begin
        Result := 'Could not save mdcap restart history. Try again.';
        Exit;
      end;
      QuitCode := QuitCode - 10;
    end;
    if (QuitCode >= 20) and (QuitCode <= 22) then
    begin
      // A portable resident supersedes restart history left by a failed attempt.
      if RegValueExists(HKCU, 'Software\mdcap', RestartValue)
        and not RegDeleteValue(HKCU, 'Software\mdcap', RestartValue) then
      begin
        Result := 'Could not clear mdcap restart history. Try again.';
        Exit;
      end;
      QuitCode := QuitCode - 20;
    end;
    if QuitCode = 0 then
    begin
      if not HoldLaunchGate then
        Result := 'Could not lock mdcap for maintenance. Close any newly launched copy and try again.';
      Exit;
    end;
    if QuitCode = 1 then
      Result := BusyMessage;
  end
  else
    Log('Could not start mdcap --quit: ' + SysErrorMessage(QuitCode));
  if Result = '' then
    Result := 'Could not verify that mdcap has exited. Quit mdcap and try again. See the setup log for details.';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Updating := RegKeyExists(HKCU, UninstallKey);
  try
    Result := StopMdcap(False);
  except
    Log(GetExceptionMessage);
    Result := 'Could not prepare the mdcap shutdown command. See the setup log for details.';
  end;
  if Result <> '' then
    Log(Result);
end;

function IsFirstInstall: Boolean;
begin
  Result := not Updating and not IsAdmin;
end;

procedure DeinitializeSetup;
begin
  ReleaseLaunchGate;
end;

procedure DeinitializeUninstall;
begin
  ReleaseLaunchGate;
end;

procedure CurStepChanged(Step: TSetupStep);
var
  Pending, ResidentExe, StartupSetting: String;
  LaunchCode: Integer;
  Value: String;
begin
  if Step <> ssPostInstall then
    Exit;
  ReleaseLaunchGate;
  Value := RestartValue;
  ResidentExe := ExpandConstant('{app}\mdcap.exe');
  if WizardIsTaskSelected('startup') then
    StartupSetting := 'on'
  else
    StartupSetting := 'off';
  if (not ExecAsOriginalUser(ResidentExe, '--configure-startup ' + StartupSetting, '', SW_HIDE, ewWaitUntilTerminated, LaunchCode)) or (LaunchCode <> 0) then
    Log('Could not save the start-at-sign-in choice: ' + IntToStr(LaunchCode));
  if Updating then
  begin
    if RegQueryStringValue(HKCU, 'Software\mdcap', Value, Pending)
      and (CompareText(Pending, ResidentExe) = 0) then
    begin
      if IsAdmin then
      begin
        Log('Skipping mdcap restart because Setup is elevated.');
        RegDeleteValue(HKCU, 'Software\mdcap', Value);
      end
      else if ExecAsOriginalUser(ResidentExe, '', '', SW_SHOWNORMAL, ewNoWait, LaunchCode) then
        RegDeleteValue(HKCU, 'Software\mdcap', Value)
      else
        Log('Could not restart mdcap: ' + SysErrorMessage(LaunchCode));
    end;
  end
  else
    RegDeleteValue(HKCU, 'Software\mdcap', Value);
  if not FileExists(ExpandConstant('{sys}\mfplat.dll')) then
  begin
    Log(MediaWarning);
    if not WizardSilent then
      MsgBox(MediaWarning, mbInformation, MB_OK);
  end;
end;

procedure UninstallError(const MessageText: String);
begin
  Log(MessageText);
  if not UninstallSilent then
    MsgBox(MessageText, mbError, MB_OK);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  ErrorText, DataRoot: String;
  Code: Integer;
begin
  DataRoot := ExpandConstant('{localappdata}\mdcap');
  if Step = usUninstall then
  begin
    ErrorText := StopMdcap(True);
    if ErrorText <> '' then
    begin
      UninstallError(ErrorText);
      Abort;
    end;
    if FileExists(DataRoot + '\takeover-backup.txt') then
    begin
      if not ExecAndLogOutput(ExpandConstant('{app}\mdcap.exe'),
        '--restore --setup-gate ' + IntToStr(GetCurrentProcessId) + ':' + IntToStr(LaunchGate),
        '', SW_HIDE, ewWaitUntilTerminated, Code, nil)
        or (Code <> 0) then
      begin
        UninstallError('Could not restore the Windows screenshot keys. Run mdcap.exe --restore for details, then retry uninstalling.');
        Abort;
      end;
      RestoredKeys := True;
    end;
  end;
  if Step = usPostUninstall then
  begin
    if RestoredKeys then
    begin
      Log('Windows screenshot key settings restored. Sign out and back in to reload the shell settings.');
      if not UninstallSilent then
        MsgBox('Windows screenshot key settings were restored. Sign out and back in for the shortcuts to take effect.', mbInformation, MB_OK);
    end;
  end;
end;
