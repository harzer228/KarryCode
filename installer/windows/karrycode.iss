; KarryCode CLI Windows Setup script (Inno Setup 6)
; Installs to %LOCALAPPDATA%\Programs\KarryCode\bin\karrycode.exe so it stays
; 100% compatible with install.ps1 and the built-in /update command.

#ifndef AppVersion
  #define AppVersion "1.0-pre.251201"
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion "1.0.0.0"
#endif
#ifndef BinaryPath
  #define BinaryPath "..\..\target\release\karrycode.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\target\installer"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "karrycode-windows-x64-setup"
#endif

[Setup]
AppId={{8E9E1F63-9C4B-4E1A-A6B2-7A14D63B8B41}
AppName=KarryCode CLI
AppVersion={#AppVersion}
AppVerName=KarryCode CLI {#AppVersion}
AppPublisher=KarryCode
AppPublisherURL=https://github.com/harzer228/KarryCode
AppSupportURL=https://t.me/KarryCode
AppUpdatesURL=https://github.com/harzer228/KarryCode/releases
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductName=KarryCode CLI
VersionInfoDescription=KarryCode CLI Setup
DefaultDirName={localappdata}\Programs\KarryCode
DefaultGroupName=KarryCode
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
SetupIconFile=..\..\assets\karrycode.ico
UninstallDisplayIcon={app}\bin\karrycode.exe
UninstallDisplayName=KarryCode CLI
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[CustomMessages]
english.AddToPath=Add karrycode to user PATH (recommended)
russian.AddToPath=Добавить karrycode в пользовательский PATH (рекомендуется)
english.StartMenuIcon=Create a Start Menu shortcut
russian.StartMenuIcon=Создать ярлык в меню «Пуск»
english.DesktopIcon=Create a Desktop shortcut
russian.DesktopIcon=Создать ярлык на рабочем столе
english.LaunchAfter=Launch KarryCode CLI
russian.LaunchAfter=Запустить KarryCode CLI
english.AdditionalTasks=Additional options:
russian.AdditionalTasks=Дополнительные параметры:

[Tasks]
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: checkedonce
Name: "startmenu"; Description: "{cm:StartMenuIcon}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: checkedonce
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:AdditionalTasks}"; Flags: unchecked

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}\bin"; DestName: "karrycode.exe"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\KarryCode CLI"; Filename: "{app}\bin\karrycode.exe"; WorkingDir: "{%USERPROFILE|{userdocs}}"; IconFilename: "{app}\bin\karrycode.exe"; Tasks: startmenu
Name: "{userdesktop}\KarryCode CLI"; Filename: "{app}\bin\karrycode.exe"; WorkingDir: "{%USERPROFILE|{userdocs}}"; IconFilename: "{app}\bin\karrycode.exe"; Tasks: desktopicon

[UninstallDelete]
Type: files; Name: "{app}\bin\karrycode.old.exe"

[Run]
Filename: "{app}\bin\karrycode.exe"; WorkingDir: "{%USERPROFILE|{userdocs}}"; Description: "{cm:LaunchAfter}"; Flags: nowait postinstall skipifsilent

[Code]
const
  EnvKey = 'Environment';

function NormalizePathEntry(const Value: String): String;
var
  S: String;
begin
  S := Trim(Value);
  if (Length(S) >= 2) and (S[1] = '"') and (S[Length(S)] = '"') then
    S := Trim(Copy(S, 2, Length(S) - 2));
  Result := RemoveBackslashUnlessRoot(S);
end;

function UpdateUserPath(const TargetDir: String; const RemoveOnly: Boolean): Boolean;
var
  CurrentPath, Rest, Entry, NormalizedTarget, Rebuilt: String;
  SepPos: Integer;
  Found, KeepEntry: Boolean;
begin
  Result := False;
  CurrentPath := '';
  RegQueryStringValue(HKEY_CURRENT_USER, EnvKey, 'Path', CurrentPath);

  NormalizedTarget := NormalizePathEntry(TargetDir);
  Rest := CurrentPath;
  Rebuilt := '';
  Found := False;

  while Rest <> '' do
  begin
    SepPos := Pos(';', Rest);
    if SepPos > 0 then
    begin
      Entry := Copy(Rest, 1, SepPos - 1);
      Delete(Rest, 1, SepPos);
    end
    else
    begin
      Entry := Rest;
      Rest := '';
    end;

    Entry := Trim(Entry);
    if Entry <> '' then
    begin
      KeepEntry := True;
      if CompareText(NormalizePathEntry(Entry), NormalizedTarget) = 0 then
      begin
        Found := True;
        if RemoveOnly then
          KeepEntry := False;
      end;

      if KeepEntry then
      begin
        if Rebuilt <> '' then
          Rebuilt := Rebuilt + ';';
        Rebuilt := Rebuilt + Entry;
      end;
    end;
  end;

  if not RemoveOnly then
  begin
    if not Found then
    begin
      if Rebuilt <> '' then
        Rebuilt := TargetDir + ';' + Rebuilt
      else
        Rebuilt := TargetDir;
      Result := RegWriteExpandStringValue(HKEY_CURRENT_USER, EnvKey, 'Path', Rebuilt);
    end;
  end
  else if Found then
  begin
    Result := RegWriteExpandStringValue(HKEY_CURRENT_USER, EnvKey, 'Path', Rebuilt);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    UpdateUserPath(ExpandConstant('{app}\bin'), False);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    UpdateUserPath(ExpandConstant('{app}\bin'), True);
end;
