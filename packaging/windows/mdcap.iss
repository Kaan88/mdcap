; Build from the repository root with ISCC.exe /DAppVersion=<version> packaging/windows/mdcap.iss.
#ifndef AppVersion
  #error Pass /DAppVersion from the workspace version
#endif
#define Dash Pos("-", AppVersion)
#if Dash > 0
  #define NumericVersion Copy(AppVersion, 1, Dash - 1)
#else
  #define NumericVersion AppVersion
#endif
#define AppGuid "F4461865-8F2D-44DD-9603-B7F0EB28112D"

[Setup]
AppId={{{#AppGuid}}
AppName=mdcap
AppVersion={#AppVersion}
AppPublisher=Kaan88
AppPublisherURL=https://github.com/Kaan88/mdcap
VersionInfoVersion={#NumericVersion}.0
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
Source: "..\..\target\release\mdcap.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\mdcap-app.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\mdcap"; Filename: "{app}\mdcap.exe"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "mdcap"; ValueData: """{app}\mdcap.exe"""; Flags: uninsdeletevalue; Tasks: startup
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "mdcap"; Flags: deletevalue; Tasks: not startup

[Run]
Filename: "{app}\mdcap.exe"; Flags: nowait runasoriginaluser; Check: RestartResident
Filename: "{app}\mdcap.exe"; Description: "Start mdcap"; Flags: nowait postinstall skipifsilent; Check: IsFirstInstall

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{{#AppGuid}}_is1';
  BusyMessage = 'mdcap is still running. Finish any capture, recording or recovery, close the editor, and quit mdcap in any other sign-in sessions. Then try again.';
  MediaWarning = 'Windows Media Foundation is missing. Screenshots are available. Install the Media Feature Pack in Windows Optional features to record or play recordings.';
var
  Updating, WasRunning, DeleteCaptures, RestoredKeys: Boolean;

function GetFileAttributes(Path: String): Cardinal;
  external 'GetFileAttributesW@kernel32.dll stdcall';

function StopMdcap(Uninstalling: Boolean): String;
var
  Exe: String;
  QuitCode: Integer;
begin
  Result := '';
  if Uninstalling then
    Exe := ExpandConstant('{app}\mdcap.exe')
  else
  begin
    // Use the new binary's safe quit protocol even when an older build is running.
    if not FileExists(ExpandConstant('{tmp}\mdcap.exe')) then
      ExtractTemporaryFile('mdcap.exe');
    Exe := ExpandConstant('{tmp}\mdcap.exe');
  end;
  if Exec(Exe, '--quit --wait', '', SW_HIDE, ewWaitUntilTerminated, QuitCode) then
  begin
    Log('mdcap --quit --wait returned ' + IntToStr(QuitCode));
    case QuitCode of
      0: Exit;
      10:
        begin
          WasRunning := True;
          Exit;
        end;
      1: Result := BusyMessage;
    end;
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

function RestartResident: Boolean;
begin
  Result := Updating and WasRunning;
end;

function IsFirstInstall: Boolean;
begin
  Result := not Updating;
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  if (Step = ssPostInstall) and not FileExists(ExpandConstant('{sys}\mfplat.dll')) then
  begin
    Log(MediaWarning);
    if not WizardSilent then
      MsgBox(MediaWarning, mbInformation, MB_OK);
  end;
end;

function CaptureDeletionChoice: Boolean;
var
  Form: TSetupForm;
  Choice: TNewCheckBox;
  ContinueButton: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(360), ScaleY(96), False, True);
  try
    Form.Caption := 'mdcap capture library';
    Form.Position := poScreenCenter;
    Choice := TNewCheckBox.Create(Form);
    Choice.Parent := Form;
    Choice.SetBounds(ScaleX(16), ScaleY(16), ScaleX(325), ScaleY(22));
    Choice.Caption := 'Also delete my captures from the mdcap library';
    Choice.Checked := False;
    ContinueButton := TNewButton.Create(Form);
    ContinueButton.Parent := Form;
    ContinueButton.SetBounds(ScaleX(251), ScaleY(56), ScaleX(93), ScaleY(26));
    ContinueButton.Caption := 'Continue';
    ContinueButton.Default := True;
    ContinueButton.ModalResult := mrOk;
    Result := (Form.ShowModal = mrOk) and Choice.Checked;
  finally
    Form.Free;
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
  ErrorText, DataRoot, LibraryPath: String;
  Code: Integer;
begin
  DataRoot := ExpandConstant('{localappdata}\mdcap');
  LibraryPath := DataRoot + '\library';
  if Step = usUninstall then
  begin
    if not UninstallSilent and DirExists(LibraryPath) then
      DeleteCaptures := CaptureDeletionChoice;
    ErrorText := StopMdcap(True);
    if ErrorText <> '' then
    begin
      UninstallError(ErrorText);
      Abort;
    end;
    if FileExists(DataRoot + '\takeover-backup.txt') then
    begin
      if not Exec(ExpandConstant('{app}\mdcap.exe'), '--restore', '', SW_HIDE, ewWaitUntilTerminated, Code)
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
    if DeleteCaptures and DirExists(LibraryPath) then
    begin
      // DelTree does not traverse links in the library. Guard its parent as well.
      if ((GetFileAttributes(DataRoot) and $400) <> 0)
        or not DelTree(LibraryPath, True, True, True) then
        UninstallError('Some or all of the mdcap capture library could not be deleted.');
    end;
    if RestoredKeys then
    begin
      Log('Windows screenshot key settings restored. Sign out and back in to reload the shell settings.');
      if not UninstallSilent then
        MsgBox('Windows screenshot key settings were restored. Sign out and back in for the shortcuts to take effect.', mbInformation, MB_OK);
    end;
  end;
end;
