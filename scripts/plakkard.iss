; The Windows installer, built by scripts\bundle-windows.ps1 with Inno Setup
; (winget install JRSoftware.InnoSetup), which passes:
;
;   /DAppVersion=0.1.0  /DArch=x64|arm64  /DSourceDir=<staged files>
;   /DOutputDir=<folder>  [/DSign, with /Ssign=<signtool command>]
;
; Installs for the current user, without admin rights (or for everyone, if
; chosen in the first dialog): plakkard.exe, and ffmpeg when bundled, under
; Programs, a Start menu entry, and an uninstaller in Settings > Apps. Settings
; (%APPDATA%\Plakkard), the Immich key and galleries are left in place when
; it's uninstalled.

#ifndef AppVersion
  #error Pass /DAppVersion=<version>
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceDir
  #error Pass /DSourceDir=<folder with plakkard.exe>
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

[Setup]
; Never change: Windows knows the installed app by it (upgrades, uninstall).
AppId={{7463E6F3-6E49-415D-B607-E6A48E37A917}
AppName=Plakkard
AppVersion={#AppVersion}
AppVerName=Plakkard {#AppVersion}
AppPublisher=Plakkard
VersionInfoVersion={#AppVersion}
VersionInfoDescription=Plakkard Setup
DefaultDirName={autopf}\Plakkard
DefaultGroupName=Plakkard
DisableProgramGroupPage=yes
DisableDirPage=auto
; Per user by default; the first dialog offers installing for everyone.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
MinVersion=10.0
SourceDir={#SourceDir}
OutputDir={#OutputDir}
OutputBaseFilename=Plakkard-{#AppVersion}-windows-{#Arch}-setup
SetupIconFile={#SourcePath}\..\assets\icon.ico
UninstallDisplayIcon={app}\plakkard.exe
UninstallDisplayName=Plakkard
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; A running Plakkard is closed before it's replaced or removed, in [Code]
; below (and reopened after an update), rather than by the Restart Manager,
; which reports failure even when the app closes.
CloseApplications=no
#ifdef Sign
SignTool=sign
SignedUninstaller=yes
#endif

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Everything staged for the zip: plakkard.exe, and ffmpeg with its license
; when bundled.
Source: "*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Plakkard"; Filename: "{app}\plakkard.exe"
Name: "{autodesktop}\Plakkard"; Filename: "{app}\plakkard.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\plakkard.exe"; Description: "{cm:LaunchProgram,Plakkard}"; Flags: nowait postinstall skipifsilent; Check: not WasRunning

[Code]
// Whether this user has Plakkard running.
function PlakkardRunning(): Boolean;
var
  Output: TExecOutput;
  ResultCode, I: Integer;
begin
  Result := False;
  if not ExecAndCaptureOutput(ExpandConstant('{sys}\tasklist.exe'),
    '/FI "IMAGENAME eq plakkard.exe" /FI "USERNAME eq ' + GetUserNameString() + '" /NH',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode, Output) then
    exit;
  for I := 0 to GetArrayLength(Output.StdOut) - 1 do
    if Pos('plakkard.exe', Lowercase(Output.StdOut[I])) > 0 then
      Result := True;
end;

var
  Running: Boolean;

// Asks Plakkard to close, as its close button does, so it saves its
// gallery; waits up to 15 s. False if it's still running.
function ClosePlakkard(): Boolean;
var
  ResultCode, Waited: Integer;
begin
  Result := True;
  if not PlakkardRunning() then
    exit;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM plakkard.exe /FI "USERNAME eq ' + GetUserNameString() + '"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Waited := 0;
  while PlakkardRunning() and (Waited < 15000) do begin
    Sleep(250);
    Waited := Waited + 250;
  end;
  Result := not PlakkardRunning();
end;

// Plakkard was open when Setup started (an update): reopen it after.
function WasRunning(): Boolean;
begin
  Result := Running;
end;

function InitializeSetup(): Boolean;
begin
  Running := PlakkardRunning();
  Result := True;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not ClosePlakkard() then
    Result := 'Plakkard is still running. Close it, then try again.';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if (CurStep = ssDone) and Running then
    ExecAsOriginalUser(ExpandConstant('{app}\plakkard.exe'), '', '', SW_SHOWNORMAL,
      ewNoWait, ResultCode);
end;

function InitializeUninstall(): Boolean;
begin
  Result := ClosePlakkard();
  if not Result then
    SuppressibleMsgBox('Plakkard is still running. Close it, then uninstall again.',
      mbError, MB_OK, IDOK);
end;
