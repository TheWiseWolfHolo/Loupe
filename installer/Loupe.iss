; Loupe Windows Installer (Inno Setup 6.5+)
; Achromatic Crystal light/dark adaptive modern per-user setup (GPL-3.0-only).
; Offline OCR models and runtime DLLs are installed on demand via scripts\install-models.ps1.

#ifndef AppVersion
  #define AppVersion "0.22.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\target\release\loupe.exe"
#endif
#ifndef OutputDirectory
  #define OutputDirectory "..\dist"
#endif

#define AppName "Loupe"
#define AppPublisher "TheWiseWolfHolo"
#define AppURL "https://github.com/TheWiseWolfHolo/Loupe"
#define AppExeName "loupe.exe"
#define AppIdGuid "{8E6F1D2A-4C93-4F8B-A1E7-2D4B59C8A3F1}"

[Setup]
AppId={{#AppIdGuid}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}
AppComments=轻量原生截图、标注、贴图、长截图、录屏与离线 OCR 工具（GPL-3.0-only）

; Architecture & user-level install (no UAC prompt; preserves in-app self-updater write access)
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest

; Per-user default install path (%LOCALAPPDATA%\Programs\Loupe)
DefaultDirName={localappdata}\Programs\Loupe
UsePreviousAppDir=yes
DirExistsWarning=no
DisableWelcomePage=no
DisableDirPage=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableFinishedPage=no
ShowLanguageDialog=no

; Running instance handling
AppMutex=Local\loupe.single.instance
CloseApplications=yes
CloseApplicationsFilter=*.exe,*.dll
RestartApplications=no

; Visuals: Windows 11 modern dynamic light/dark style matched to Loupe Achromatic Crystal palette
WizardStyle=modern dynamic windows11 hidebevels
WizardBackColor=#F6F6F7
WizardBackColorDynamicDark=#141416
WizardImageBackColor=#EBEBEE
WizardImageBackColorDynamicDark=#202023
WizardSmallImageBackColor=#F6F6F7
WizardSmallImageBackColorDynamicDark=#141416
WizardImageFile=assets\wizard-side-light.png
WizardImageFileDynamicDark=assets\wizard-side-dark.png
WizardSmallImageFile=assets\wizard-small-light.png
WizardSmallImageFileDynamicDark=assets\wizard-small-dark.png
WizardImageStretch=yes
WizardKeepAspectRatio=yes
WizardSizePercent=115,115

; Icons & uninstall metadata
SetupIconFile=..\assets\icons\app.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
UninstallFilesDir={app}

; Output & compression
OutputDir={#OutputDirectory}
OutputBaseFilename=Loupe-{#AppVersion}-Setup
Compression=lzma2/ultra64
SolidCompression=yes
LZMAUseSeparateProcess=yes

; File version metadata on Setup.exe
VersionInfoVersion={#AppVersion}.0
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} 安装程序

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "{cm:AutoStartProgram,{#AppName}}"; GroupDescription: "{cm:AutoStartProgramGroupDescription}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\models.lock.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\scripts\install-models.ps1"; DestDir: "{app}\scripts"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Comment: "Loupe 原生截图与离线识别"
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Comment: "Loupe 原生截图与离线识别"; Tasks: desktopicon

[Registry]
; Matches src/app/autostart.rs exactly: HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Loupe = "<exe>"
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\loupe.exe.old.*"
Type: files; Name: "{app}\loupe.exe.new.*"
Type: dirifempty; Name: "{app}\scripts"
Type: dirifempty; Name: "{app}"

[Code]
function NormalizeDir(const S: string): string;
begin
  Result := LowerCase(RemoveBackslashUnlessRoot(Trim(S)));
end;

function IsSubPathOf(const Candidate, BaseDir: string): Boolean;
var
  C, B: string;
begin
  C := NormalizeDir(Candidate);
  B := NormalizeDir(BaseDir);
  if (B = '') or (C = '') then
  begin
    Result := False;
    Exit;
  end;
  Result := (C = B) or (Copy(C, 1, Length(B) + 1) = B + '\');
end;

function IsProtectedSystemDir(const Dir: string): Boolean;
begin
  Result :=
    IsSubPathOf(Dir, ExpandConstant('{commonpf}')) or
    IsSubPathOf(Dir, ExpandConstant('{commonpf32}')) or
    IsSubPathOf(Dir, ExpandConstant('{win}'));
end;

procedure StopRunningLoupe();
var
  ResultCode: Integer;
begin
  if CheckForMutexes('Local\loupe.single.instance') then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM loupe.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(500);
    if CheckForMutexes('Local\loupe.single.instance') then
    begin
      Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM loupe.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      Sleep(400);
    end;
  end;
end;

procedure InitializeWizard();
var
  HintLabel: TNewStaticText;
begin
  HintLabel := TNewStaticText.Create(WizardForm);
  HintLabel.Parent := WizardForm.SelectDirPage;
  HintLabel.Left := WizardForm.DirEdit.Left;
  HintLabel.Top := WizardForm.DirEdit.Top + WizardForm.DirEdit.Height + ScaleY(12);
  HintLabel.Width := WizardForm.SelectDirPage.Width - WizardForm.DirEdit.Left - ScaleX(8);
  HintLabel.WordWrap := True;
  HintLabel.AutoSize := True;
  HintLabel.Caption := '默认安装在当前用户目录下，无需管理员权限，支持软件内检查更新。离线 OCR 模型可在安装后按需运行 scripts\install-models.ps1 获取。';
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  SelectedDir: string;
begin
  Result := True;
  if CurPageID = wpSelectDir then
  begin
    SelectedDir := WizardDirValue();
    if IsProtectedSystemDir(SelectedDir) then
    begin
      SuppressibleMsgBox(
        '所选目录位于受系统保护的系统路径（' + SelectedDir + '），当前用户安装模式没有写入权限，且会导致后续无法在软件内自动更新。' + #13#10#13#10 +
        '建议改为：' + ExpandConstant('{localappdata}\Programs\Loupe'),
        mbError, MB_OK, IDOK);
      Result := False;
      Exit;
    end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): string;
begin
  Result := '';
  StopRunningLoupe();
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningLoupe();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: string;
  RunVal: string;
  AppExe: string;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    AppExe := NormalizeDir(ExpandConstant('{app}\{#AppExeName}'));
    if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#AppName}', RunVal) then
    begin
      StringChangeEx(RunVal, '"', '', True);
      if NormalizeDir(RunVal) = AppExe then
        RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#AppName}');
    end;

    if not UninstallSilent then
    begin
      DataDir := ExpandConstant('{userappdata}\loupe');
      if DirExists(DataDir) then
      begin
        if MsgBox(
          '是否同时删除个人设置、快捷键配置、离线 OCR 模型与贴图缓存？' + #13#10 +
          '（' + DataDir + '）' + #13#10#13#10 +
          '选择「否」将保留配置，方便以后重装时直接恢复。',
          mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        begin
          DelTree(DataDir, True, True, True);
        end;
      end;
    end;
  end;
end;
