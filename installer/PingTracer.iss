; The PingTracer installer for Windows, compiled with Inno Setup 6.3 or newer (https://jrsoftware.org/isinfo.php) by
; build_win_release.cmd, which passes AppVersion, SourceExe, OutputDir and OutputName.
;
; It installs for the whole computer and asks nothing: one page says what will happen.  Installing over another version
; closes the PingTracer windows, stops the service, and brings them all back afterwards.  PingTracer.exe does that work
; (app/src/update.rs says how); this script only runs it at the right moments.
;
; Silent use:
;   PingTracer-<version>-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
;   "C:\Program Files\PingTracer\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART [/DELETEDATA]
; A silent uninstall keeps settings, logs and graph data unless /DELETEDATA is given.

#ifndef AppVersion
  #error Run build_win_release.cmd, which passes the version and the paths.
#endif

[Setup]
; Never change AppId: it is how a version finds the one that is installed.
AppId=PingTracer
AppName=PingTracer
AppVersion={#AppVersion}
AppVerName=PingTracer {#AppVersion}
AppPublisher=bp2008
AppPublisherURL=https://github.com/bp2008/pingtracer
AppSupportURL=https://github.com/bp2008/pingtracer/issues
UninstallDisplayName=PingTracer
UninstallDisplayIcon={app}\PingTracer.exe
SetupIconFile=..\app\icons\icon.ico
DefaultDirName={autopf}\PingTracer
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableWelcomePage=yes
DisableDirPage=yes
DisableProgramGroupPage=yes
; PingTracer.exe closes and opens the windows, with what they showed; Windows' own way would lose that.
CloseApplications=no
RestartApplications=no
SetupMutex=PingTracerSetup,Global\PingTracerSetup
OutputDir={#OutputDir}
OutputBaseFilename={#OutputName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Files]
; ignoreversion: whatever is installed is replaced, also by an older version.
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "PingTracer.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\PingTracer"; Filename: "{app}\PingTracer.exe"

[Run]
Filename: "{app}\PingTracer.exe"; Description: "{cm:LaunchProgram,PingTracer}"; Flags: postinstall nowait skipifsilent; Check: NoWindowsToReopen

[Code]
var
  InstalledVersion: String;
  { Windows and the service were closed, and are not back yet. }
  Closed: Boolean;
  HadWindows: Boolean;

{ ----- Versions ----- }

{ The kind of prerelease: 1 alpha, 2 beta, 3 release candidate, 4 none (a release); 0 another, such as "dev". }
function PrereleaseKind(Name: String): Integer;
begin
  if Name = 'a' then Result := 1
  else if Name = 'b' then Result := 2
  else if Name = 'rc' then Result := 3
  else if Name = '' then Result := 4
  else Result := 0;
end;

{ Splits "3.0.0-a6" into 3.0.0, "a" and 6. }
procedure SplitVersion(Version: String; var Number: Int64; var Name: String; var Count: Integer);
var
  P: Integer;
  Digits: String;
begin
  Name := '';
  Digits := '';
  P := Pos('-', Version);
  if P > 0 then
  begin
    Name := Lowercase(Copy(Version, P + 1, Length(Version)));
    Version := Copy(Version, 1, P - 1);
    while (Length(Name) > 0) and (Name[Length(Name)] >= '0') and (Name[Length(Name)] <= '9') do
    begin
      Digits := Name[Length(Name)] + Digits;
      SetLength(Name, Length(Name) - 1);
    end;
  end;
  Count := StrToIntDef(Digits, 0);
  if not StrToVersion(Version, Number) then
    Number := 0;
end;

{ What installing New over Old is called.  "Replace" if they cannot be compared (3.0.0-dev6 and 3.0.0-a6). }
function InstallVerb(Old, New: String): String;
var
  OldNumber, NewNumber: Int64;
  OldName, NewName: String;
  OldCount, NewCount, Order: Integer;
begin
  if Old = '' then
  begin
    Result := 'Install';
    exit;
  end;
  if Old = New then
  begin
    Result := 'Reinstall';
    exit;
  end;
  SplitVersion(Old, OldNumber, OldName, OldCount);
  SplitVersion(New, NewNumber, NewName, NewCount);
  Order := ComparePackedVersion(NewNumber, OldNumber);
  if Order = 0 then
  begin
    if OldName = NewName then
      Order := NewCount - OldCount
    else if (PrereleaseKind(OldName) > 0) and (PrereleaseKind(NewName) > 0) then
      Order := PrereleaseKind(NewName) - PrereleaseKind(OldName);
  end;
  if Order > 0 then Result := 'Upgrade'
  else if Order < 0 then Result := 'Downgrade'
  else Result := 'Replace';
end;

{ ----- The page ----- }

function InitializeSetup(): Boolean;
begin
  if not RegQueryStringValue(HKLM, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\PingTracer_is1', 'DisplayVersion', InstalledVersion) then
    InstalledVersion := '';
  Result := True;
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo, MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
begin
  if InstalledVersion = '' then
    Result := 'Version to install:' + NewLine + Space + '{#AppVersion}'
  else
    Result := 'Installed version:' + NewLine + Space + InstalledVersion + NewLine + NewLine +
      'Version to install:' + NewLine + Space + '{#AppVersion}' + NewLine + NewLine +
      'Your settings and graph data are kept.  Open PingTracer windows and the' + NewLine +
      'PingTracer service are closed, and start again when the installation is done.';
  Result := Result + NewLine + NewLine + 'Folder:' + NewLine + Space + ExpandConstant('{app}');
end;

procedure CurPageChanged(CurPageID: Integer);
var
  Verb: String;
begin
  if CurPageID = wpReady then
  begin
    Verb := InstallVerb(InstalledVersion, '{#AppVersion}');
    WizardForm.PageNameLabel.Caption := Verb + ' PingTracer';
    WizardForm.PageDescriptionLabel.Caption := '';
    WizardForm.ReadyLabel.Caption := 'Click ' + Verb + ' to continue.';
    WizardForm.NextButton.Caption := '&' + Verb;
  end;
end;

{ ----- Closing and reopening ----- }

{ Runs a command of PingTracer.exe that writes its errors to a file.  Returns its exit code (-1: could not run). }
function RunCommand(Exe, Params: String; var Error: String): Integer;
var
  ErrorFile: String;
  Lines: TArrayOfString;
  I: Integer;
begin
  Error := '';
  ErrorFile := ExpandConstant('{tmp}\error.txt');
  DeleteFile(ErrorFile);
  if not Exec(Exe, Params + ' "' + ErrorFile + '"', '', SW_HIDE, ewWaitUntilTerminated, Result) then
  begin
    Error := 'Unable to run ' + Exe + ': ' + SysErrorMessage(Result);
    Result := -1;
    exit;
  end;
  if Result <> 0 then
  begin
    if LoadStringsFromFile(ErrorFile, Lines) then
      for I := 0 to GetArrayLength(Lines) - 1 do
        Error := Error + Lines[I] + #13#10;
    if Error = '' then
      Error := ExtractFileName(Exe) + ' ended with exit code ' + IntToStr(Result) + '.';
  end;
end;

function NoWindowsToReopen(): Boolean;
begin
  Result := not HadWindows;
end;

{ After an installation that did not happen: what ran before runs again. }
procedure PutBack();
var
  Error, Exe: String;
  Code: Integer;
begin
  if not Closed then
    exit;
  Closed := False;
  RunCommand(ExpandConstant('{tmp}\PingTracer.exe'), '--cancel-update', Error);
  { The person who runs Setup may not be allowed to use the administrator's temporary folder. }
  Exe := ExpandConstant('{app}\PingTracer.exe');
  if not FileExists(Exe) then
    Exe := ExpandConstant('{tmp}\PingTracer.exe');
  ExecAsOriginalUser(Exe, '--reopen-windows original', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Find: TFindRec;
begin
  ExtractTemporaryFile('PingTracer.exe');
  Closed := True;
  RunCommand(ExpandConstant('{tmp}\PingTracer.exe'), '--prepare-update "' + ExpandConstant('{app}\PingTracer.exe') + '"', Result);
  HadWindows := FindFirst(ExpandConstant('{commonappdata}\PingTracer\update\*.window'), Find);
  if HadWindows then
    FindClose(Find);
  if Result <> '' then
    PutBack();
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Error: String;
  Code: Integer;
begin
  if CurStep = ssPostInstall then
  begin
    Closed := False;
    if RunCommand(ExpandConstant('{app}\PingTracer.exe'), '--finish-update', Error) <> 0 then
      SuppressibleMsgBox(Error, mbError, MB_OK, IDOK);
    ExecAsOriginalUser(ExpandConstant('{app}\PingTracer.exe'), '--reopen-windows', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

procedure DeinitializeSetup();
begin
  PutBack();
end;

{ ----- Uninstalling ----- }

function HasParameter(Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Name) = 0 then
      Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Exe, Error, Data: String;
  Code: Integer;
begin
  if CurUninstallStep <> usUninstall then
    exit;
  Data := 'keep';
  if HasParameter('/DELETEDATA') then
    Data := 'delete'
  else if not UninstallSilent then
    if MsgBox('Also delete PingTracer''s settings, logs and graph data?' + #13#10#13#10 + 'This cannot be undone.  If you may install PingTracer again, choose No.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      Data := 'delete';
  Exe := ExpandConstant('{app}\PingTracer.exe');
  if not FileExists(Exe) then
    exit;
  repeat
    Code := RunCommand(Exe, '--remove-installation ' + Data, Error);
    { 2: only (some of) the data could not be deleted. }
    if Code = 2 then
      SuppressibleMsgBox(Error, mbError, MB_OK, IDOK)
    else if Code <> 0 then
      if SuppressibleMsgBox(Error, mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
        Abort();
  until (Code = 0) or (Code = 2);
end;
