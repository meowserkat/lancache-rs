; Windows installer for lancache-rs (Inno Setup 6).
; Built by .github/workflows/release.yml:  ISCC /DAppVersion=0.0.12 dist\windows\lancache.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{6C3F0B7E-2E4A-4C55-9C1B-7A1D3F5E9B21}
AppName=lancache-rs
AppVersion={#AppVersion}
AppVerName=lancache-rs {#AppVersion}
AppPublisher=meowserkat
AppPublisherURL=https://github.com/meowserkat/claude-projects/tree/main/lancache-rs
DefaultDirName={autopf}\lancache-rs
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\out
OutputBaseFilename=lancache-rs-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
LicenseFile=..\..\LICENSE
UninstallDisplayIcon={app}\lancache.exe
UninstallDisplayName=lancache-rs

[Files]
Source: "..\..\target\release\lancache.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\dashboard\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\docs\lan-party-checklist.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\lancache-rs\lancache dashboard"; Filename: "http://127.0.0.1:9581/"
Name: "{autoprograms}\lancache-rs\Check lancache (diagnose)"; Filename: "{cmd}"; Parameters: "/k ""{app}\lancache.exe"" diagnose"
Name: "{autoprograms}\lancache-rs\Edit settings"; Filename: "notepad.exe"; Parameters: """{commonappdata}\lancache\lancache.toml"""
Name: "{autoprograms}\lancache-rs\Uninstall lancache-rs"; Filename: "{uninstallexe}"

[Run]
Filename: "http://127.0.0.1:9581/"; Description: "Open the lancache dashboard"; Flags: postinstall shellexec nowait skipifsilent

[UninstallRun]
Filename: "{app}\lancache.exe"; Parameters: "service uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"

[Code]
// Stop the running service before its files are replaced (upgrades).
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if Exec(ExpandConstant('{sys}\sc.exe'), 'stop lancache', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0) then
    Sleep(4000);
  Result := '';
end;

// Write the config (first install only) and install and start the service.
procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
  Log: String;
  Output: AnsiString;
  NL: String;
begin
  if CurStep <> ssPostInstall then
    exit;
  Log := ExpandConstant('{app}\setup.log');
  WizardForm.StatusLabel.Caption := 'Setting up the lancache service...';
  Exec(ExpandConstant('{cmd}'),
       '/c ""' + ExpandConstant('{app}\lancache.exe') + '" setup > "' + Log + '" 2>&1"',
       '', SW_HIDE, ewWaitUntilTerminated, Code);
  LoadStringFromFile(Log, Output);
  NL := Chr(13) + Chr(10);
  if Code <> 0 then
    MsgBox('lancache was installed, but setup could not finish:' + NL + NL + String(Output) + NL +
      'Fix the problem, then run "lancache.exe setup" from an Administrator prompt in ' +
      ExpandConstant('{app}') + '.', mbError, MB_OK)
  else if not WizardSilent then
    MsgBox(String(Output), mbInformation, MB_OK);
end;
