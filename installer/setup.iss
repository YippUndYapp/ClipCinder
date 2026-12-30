; ClipCinder setup (Inno Setup 6.7). Build the program first, then:
;   iscc installer\setup.iss

#define AppName "ClipCinder"
#define AppExe "ClipCinder.exe"
#ifndef AppVersion
  #define AppVersion "1.0.1"
#endif
#define Url "https://github.com/YippUndYapp/ClipCinder"
#define Ffmpeg "ffmpeg\ffmpeg-9.1-essentials_build"
#define Plugin "com.clipcinder.streamdeck.streamDeckPlugin"

[Setup]
AppId={{6B1F4E52-9C3A-4F0E-9D57-2A8C71E4B906}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Yipp und Yapp
AppPublisherURL={#Url}
VersionInfoVersion={#AppVersion}
; Per user, so the Backup folder beside the program stays writable.
PrivilegesRequired=lowest
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={autopf}\ClipCinder
DisableProgramGroupPage=yes
OutputDir=dist
OutputBaseFilename=ClipCinder-Setup
SetupIconFile=..\assets\clipcinder.ico
UninstallDisplayIcon={app}\{#AppExe}
WizardStyle=modern dynamic windows11
WizardSmallImageFile=..\assets\icon.png
WizardSmallImageFileDynamicDark=..\assets\icon.png
Compression=lzma2/max
SolidCompression=yes
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "zh"; MessagesFile: "languages\ChineseSimplified.isl"
Name: "tw"; MessagesFile: "languages\ChineseTraditional.isl"

[CustomMessages]
en.Deck=Add the Stream Deck buttons
de.Deck=Stream-Deck-Tasten hinzufügen
fr.Deck=Ajouter les touches Stream Deck
es.Deck=Añadir los botones de Stream Deck
it.Deck=Aggiungi i tasti Stream Deck
pt.Deck=Adicionar os botões do Stream Deck
ru.Deck=Добавить кнопки Stream Deck
ko.Deck=Stream Deck 버튼 추가
zh.Deck=添加 Stream Deck 按键
tw.Deck=加入 Stream Deck 按鍵
en.Kept=Your clips, settings and playtime are still on this PC. You can find settings and playtime here:
de.Kept=Deine Clips, Einstellungen und Spielzeit sind noch auf diesem PC. Einstellungen und Spielzeit findest du hier:
fr.Kept=Tes clips, réglages et temps de jeu sont toujours sur ce PC. Réglages et temps de jeu se trouvent ici :
es.Kept=Tus clips, ajustes y tiempo de juego siguen en este PC. Los ajustes y el tiempo de juego están aquí:
it.Kept=Le tue clip, le impostazioni e il tempo di gioco sono ancora su questo PC. Impostazioni e tempo di gioco sono qui:
pt.Kept=Seus clipes, configurações e tempo de jogo continuam neste PC. Configurações e tempo de jogo estão aqui:
ru.Kept=Твои клипы, настройки и время игры остались на этом компьютере. Настройки и время игры лежат здесь:
ko.Kept=클립, 설정, 플레이 시간은 이 PC에 그대로 남아 있습니다. 설정과 플레이 시간 위치:
zh.Kept=你的片段、设置和游戏时长仍保留在这台电脑上。设置和游戏时长位于：
tw.Kept=你的片段、設定和遊戲時間仍保留在這台電腦上。設定和遊戲時間位於：

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\clipcinder.exe"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
Source: "{#Ffmpeg}\bin\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Ffmpeg}\bin\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Ffmpeg}\LICENSE"; DestDir: "{app}"; DestName: "ffmpeg-LICENSE.txt"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\App\{#Plugin}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; The autostart switched on inside the program goes away with it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "ClipCinder"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\{#AppExe}"; Parameters: "{code:Relaunch}"; Flags: nowait; Check: Updating
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent; Check: not Updating
Filename: "{app}\{#Plugin}"; Description: "{cm:Deck}"; Flags: shellexec postinstall skipifsilent unchecked; Check: HasStreamDeck

[Code]
const
  Mutex = 'ClipCinder.SingleInstance';

function Updating: Boolean;
begin
  Result := ExpandConstant('{param:update|0}') = '1';
end;

function Relaunch(Value: String): String;
begin
  Result := ExpandConstant('{param:relaunch|}');
end;

{ Asks to close a running ClipCinder. An update starts setup while it is still closing, so that is waited for. }
function Closed: Boolean;
var
  Tries: Integer;
begin
  if Updating then
    for Tries := 1 to 300 do
      if CheckForMutexes(Mutex) then Sleep(100);
  Result := True;
  while Result and CheckForMutexes(Mutex) do
    Result := SuppressibleMsgBox(FmtMessage(SetupMessage(msgSetupAppRunningError), ['ClipCinder']), mbError, MB_OKCANCEL, IDCANCEL) = IDOK;
end;

function InitializeSetup: Boolean;
begin
  Result := Closed;
end;

function InitializeUninstall: Boolean;
begin
  Result := Closed;
end;

function HasStreamDeck: Boolean;
begin
  Result := DirExists(ExpandConstant('{userappdata}\Elgato\StreamDeck'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and not UninstallSilent then
    MsgBox(CustomMessage('Kept') + #13#10#13#10 + ExpandConstant('{userappdata}\ClipCinder') + #13#10 + ExpandConstant('{localappdata}\ClipCinder-Playtime'), mbInformation, MB_OK);
end;
