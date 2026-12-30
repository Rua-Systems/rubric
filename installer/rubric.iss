; The Windows installer. Build it with tools\build-installer.ps1.
;
; It installs for the current user only, so it needs no administrator rights.
; tools\explorer-menu.ps1 uses the same folder and registry keys; installing
; over it takes its place.

#define Root AddBackslash(SourcePath) + ".."
; Another name gives a separate installation, to try the installer out.
#ifndef AppName
  #define AppName "Rubric"
#endif
#ifndef Exe
  #define Exe Root + "\target\release\rubric.exe"
#endif
#define AppVersion GetStringFileInfo(Exe, PRODUCT_VERSION)
#if AppVersion == ""
  #error The program is missing or has no version. Run tools\build-installer.ps1.
#endif

[Setup]
; Never change the id: it is how an update finds the installed version.
AppId={#AppName}.RuaSystems.Editor
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=RUA Systems
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.18362
ChangesAssociations=yes
CloseApplications=yes
RestartApplications=no
WizardStyle=modern
SetupIconFile={#Root}\crates\app\assets\icon\rubric.ico
UninstallDisplayIcon={app}\rubric.exe
UninstallDisplayName={#AppName}
OutputDir={#Root}\target\installer
OutputBaseFilename={#LowerCase(StringChange(AppName, " ", "-"))}-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"

[CustomMessages]
en.OpenWith=Open with {#AppName}
tr.OpenWith={#AppName} ile aç
en.MenuGroup=Right-click menu in Explorer:
tr.MenuGroup=Dosya Gezgini sağ tık menüsü:
en.MenuFolders=Add "Open with {#AppName}" to folders and drives
tr.MenuFolders=Klasörlere ve sürücülere "{#AppName} ile aç" ekle
en.MenuMarkdown=Add "Open with {#AppName}" to Markdown files
tr.MenuMarkdown=Markdown dosyalarına "{#AppName} ile aç" ekle

[Tasks]
Name: "folders"; Description: "{cm:MenuFolders}"; GroupDescription: "{cm:MenuGroup}"
Name: "markdown"; Description: "{cm:MenuMarkdown}"; GroupDescription: "{cm:MenuGroup}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "rubric.exe"; Flags: ignoreversion
Source: "{#Root}\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#Root}\target\installer\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\rubric.exe"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\rubric.exe"; Tasks: desktopicon

[Registry]
; A task that is switched off in a later installation takes its keys away.
#define Folder(str Key) \
  "Root: HKCU; Subkey: ""Software\Classes\" + Key + "\shell\" + AppName + """; Flags: deletekey; Tasks: not folders" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\" + Key + "\shell\" + AppName + """; ValueType: string; ValueData: ""{cm:OpenWith}""; Flags: uninsdeletekey; Tasks: folders" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\" + Key + "\shell\" + AppName + """; ValueType: string; ValueName: ""Icon""; ValueData: """"""{app}\rubric.exe""""""; Tasks: folders" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\" + Key + "\shell\" + AppName + "\command""; ValueType: string; ValueData: """"""{app}\rubric.exe"""" """"%V\.""""""; Tasks: folders"
; "%V\.": a drive's path ends with a backslash, which would escape the quote.
#emit Folder("Directory")
#emit Folder("Directory\Background")
#emit Folder("Drive")

#define Markdown(str Ext) \
  "Root: HKCU; Subkey: ""Software\Classes\SystemFileAssociations\" + Ext + "\shell\" + AppName + """; Flags: deletekey; Tasks: not markdown" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\SystemFileAssociations\" + Ext + "\shell\" + AppName + """; ValueType: string; ValueData: ""{cm:OpenWith}""; Flags: uninsdeletekey; Tasks: markdown" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\SystemFileAssociations\" + Ext + "\shell\" + AppName + """; ValueType: string; ValueName: ""Icon""; ValueData: """"""{app}\rubric.exe""""""; Tasks: markdown" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\SystemFileAssociations\" + Ext + "\shell\" + AppName + "\command""; ValueType: string; ValueData: """"""{app}\rubric.exe"""" """"%1""""""; Tasks: markdown" + NewLine + \
  "Root: HKCU; Subkey: ""Software\Classes\" + Ext + "\OpenWithProgids""; ValueType: string; ValueName: """ + AppName + ".Markdown""; ValueData: """"; Flags: uninsdeletevalue"
#emit Markdown(".md")
#emit Markdown(".markdown")
#emit Markdown(".mdx")

; Rubric in the "Open with" list of Markdown files.
Root: HKCU; Subkey: "Software\Classes\{#AppName}.Markdown"; ValueType: string; ValueData: "Markdown"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#AppName}.Markdown\DefaultIcon"; ValueType: string; ValueData: """{app}\rubric.exe"",0"
Root: HKCU; Subkey: "Software\Classes\{#AppName}.Markdown\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"
Root: HKCU; Subkey: "Software\Classes\{#AppName}.Markdown\shell\open\command"; ValueType: string; ValueData: """{app}\rubric.exe"" ""%1"""

[Run]
Filename: "{app}\rubric.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
