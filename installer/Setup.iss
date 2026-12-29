; The Setup and Uninstall wizards, made with Inno Setup. tools\Package.ps1 builds this.
; They copy and delete files. For the rest they run "t1winbridge setup": see
; service\src\setup.rs, which is where the reasons are.
#ifndef Version
  #error Run tools\Package.ps1, which passes the version.
#endif
#define Name "T1WinBridge"
; Windows shows the name of this file when it asks for permission.
#define Remover "Uninstall T1WinBridge"
; With /SILENT alone, Inno Setup asks nothing and shows only the progress. The rest is here.
#define Pages "/SILENT /NORESTART /WIZARD /LOG"
; The app creates one of these while it is open. The first name is from versions for one person,
; and is seen only where that person is signed in.
#define AppMutex "T1WinBridge.App,Global\T1WinBridge.App"
#define Entry "Software\Microsoft\Windows\CurrentVersion\Uninstall\T1WinBridge_is1"
#ifndef Programs
  #define Programs "..\build\target\release"
#endif

[Setup]
#ifdef Test
; For tools\Test-Installer.ps1: no administrator rights, nothing outside one folder.
#define Menu "{app}"
AppId=T1WinBridge.Test
DefaultDirName={#Test}
PrivilegesRequired=lowest
CreateUninstallRegKey=no
#else
#define Menu "{autoprograms}"
AppId=T1WinBridge
DefaultDirName={autopf}\T1WinBridge
PrivilegesRequired=admin
AppMutex={#AppMutex}
SetupMutex=Global\T1WinBridge.Setup
#endif
AppName={#Name}
AppVersion={#Version}
AppVerName={#Name}
AppPublisher=Mustafa Sabur
UninstallDisplayName={#Name}
UninstallDisplayIcon={app}\T1WinBridgeApp.exe
VersionInfoVersion={#Version}
VersionInfoDescription={#Name} Setup
MinVersion=10.0.22000
SetupArchitecture=x64
ArchitecturesAllowed=x64os
; Always the same folder. The recovery guide names it.
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableWelcomePage=no
CloseApplications=no
; In the TEMP folder, for when something goes wrong.
SetupLogging=yes
UninstallLogging=yes
WizardStyle=modern dynamic
WizardImageFile=..\assets\wizard.png,..\assets\wizard-200.png
WizardSmallImageFile=..\assets\wizard-small.png,..\assets\wizard-small-200.png
; Without these, Inno Setup shows its own pictures in dark mode.
WizardImageFileDynamicDark=..\assets\wizard.png,..\assets\wizard-200.png
WizardSmallImageFileDynamicDark=..\assets\wizard-small.png,..\assets\wizard-small-200.png
SetupIconFile=..\assets\app.ico
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\build
OutputBaseFilename={#Name}-Setup-{#Version}

[Messages]
SetupAppTitle={#Name}
SetupWindowTitle={#Name}
UninstallAppFullTitle={#Name}
WelcomeLabel1=Touch ID and Touch Bar for Windows
WelcomeLabel2=Setup adds the Touch ID sensor of your MacBook Pro to the Windows sign-in screen. Up to three people can use it, each with one or two fingers.%n%nIt also draws the keys on the Touch Bar, because Apple's own keys stop working while Touch ID is on. They do the same as before.%n%nYour password and PIN keep working. You can remove it at any time in Windows Settings > Apps.
ClickNext=
SetupAppRunningError=%1 is still open. Close it, then choose OK.%n%nIs another person signed in to Windows? Then it can be open there.
UninstallAppRunningError=%1 is still open. Close it, then choose OK.%n%nIs another person signed in to Windows? Then it can be open there.
WindowsVersionNotSupported=This program needs Windows 11, 64-bit (x64).
PreparingDesc=Apple's files for the sensor are copied first, to be safe.
FinishedHeadingLabel=Installed
FinishedLabel=One thing is left: saving your finger. It takes about two minutes. After that you can add a second finger, or other people.%n%nWas this an update? Then all saved fingers and passwords are still there.
FinishedLabelNoIcons=One thing is left: saving your finger. It takes about two minutes. After that you can add a second finger, or other people.%n%nWas this an update? Then all saved fingers and passwords are still there.
FinishedRestartLabel=One file is still in use, so the Mac has to be restarted. That happens when another person is signed in to Windows.%n%nLet other people save their work and sign out first. Do you want to restart now?
FinishedRestartMessage=One file is still in use, so the Mac has to be restarted. That happens when another person is signed in to Windows.%n%nLet other people save their work and sign out first. Do you want to restart now?
ClickFinish=
ConfirmUninstall=Remove %1?%n%nThis also deletes all saved fingers and stored passwords. Everyone's Windows password and PIN keep working.
UninstalledAll=%1 was removed.%n%nIf the Touch Bar is dark now, hold Shift while you choose Shut down in the Start menu. A restart is not enough.
WizardUninstalling=Removing
UninstallStatusLabel=This takes less than a minute.

[Dirs]
; An update makes a new list of what to remove, and leaves out what was there before.
Name: "{app}"; Flags: uninsalwaysuninstall
Name: "{app}\licenses"; Flags: uninsalwaysuninstall

[Files]
; Used before anything is installed.
Source: "{#Programs}\t1winbridge.exe"; Flags: dontcopy
Source: "{#Programs}\t1winbridge.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Programs}\T1WinBridgeService.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Programs}\T1WinBridgeApp.exe"; DestDir: "{app}"; Flags: ignoreversion
; The sign-in screen of another account can still have this one open.
Source: "{#Programs}\T1WinBridgeTile.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace uninsrestartdelete
Source: "..\docs\Recovery.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\build\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion

[UninstallDelete]
; Also what an older version left there, and the name that the recovery guide gives the tile if
; Safe Mode does not start. It is always the same folder, see PrepareToInstall.
Type: files; Name: "{app}\*"
Type: files; Name: "{app}\licenses\*"

[Icons]
Name: "{#Menu}\{#Name}"; Filename: "{app}\T1WinBridgeApp.exe"

[Run]
Filename: "{app}\T1WinBridgeApp.exe"; Description: "Open {#Name} now"; Flags: postinstall nowait skipifsilent runascurrentuser

[Code]
var
  Prepared, Done, Experimental: Boolean;
  Problem: String;

{ Run one step of "t1winbridge setup". Words is what it had to say on its error output. }
function Step(const Folder, What: String; var Words: String): Boolean;
var
  Code, I: Integer;
  Output: TExecOutput;
begin
  Words := '';
  try
    Result := ExecAndCaptureOutput(AddBackslash(Folder) + 't1winbridge.exe', 'setup ' + What, '',
      SW_SHOWNORMAL, ewWaitUntilTerminated, Code, Output) and (Code = 0);
    for I := 0 to GetArrayLength(Output.StdErr) - 1 do
      Words := Words + Output.StdErr[I] + #13#10;
  except
    Result := False;
    Words := GetExceptionMessage;
  end;
  Words := Trim(Words);
  if not Result and (Words = '') then
    Words := 'A part of Setup did not start or stopped early (' + What + ').';
  Log(What + ': ' + Words);
end;

{ Both services would control the same T1 and sign-in tile. }
function OldInstalled: Boolean;
begin
#ifdef Test
  Result := GetEnv('T1WINBRIDGE_SIM_LEGACY') = 'installed';
#else
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\T1Login') or
    RegKeyExists(HKLM, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\T1Login_is1');
#endif
end;

{ The old uninstaller keeps these only if it could not undo a change to the T1. This version has
  its own names for them, so it would neither see that change nor undo it. }
function OldUnfinished: Boolean;
begin
#ifdef Test
  Result := GetEnv('T1WINBRIDGE_SIM_LEGACY') = 'unfinished';
#else
  Result := RegValueExists(HKLM, 'Software\T1Login', 'Unfinished') or
    RegValueExists(HKLM, 'Software\T1Login', 'TouchBar') or
    FileExists(ExpandConstant('{commonappdata}\T1Login.Private\switch.bin'));
#endif
end;

{ A successful check with a warning means a known but untested T1 Mac. }
function InitializeSetup: Boolean;
var
  Words: String;
begin
  Result := False;
  if OldInstalled then begin
    SuppressibleMsgBox('Uninstall Fingerprint Sign-in for Boot Camp in Windows Settings > Apps, ' +
      'then shut down fully before installing T1WinBridge. You will need to enroll again.',
      mbCriticalError, MB_OK, IDOK);
    Exit;
  end;
  if OldUnfinished then begin
    SuppressibleMsgBox('Fingerprint Sign-in for Boot Camp was removed, but one of its changes to ' +
      'the T1 is not undone yet. Only that program can do it.' + #13#10#13#10 +
      'If T1WinBridge is installed already, uninstall it first. ' +
      'Run the old Setup once more (version 0.3.2), uninstall it in Windows Settings > Apps, and shut ' +
      'down fully. Then open this Setup again. Nothing was changed.',
      mbCriticalError, MB_OK, IDOK);
    Exit;
  end;
  ExtractTemporaryFile('t1winbridge.exe');
  Result := Step(ExpandConstant('{tmp}'), 'check', Words);
  if not Result then begin
    SuppressibleMsgBox(Words, mbCriticalError, MB_OK, IDOK);
    Exit;
  end;
  if Words <> '' then begin
    Result := False;
    if WizardSilent then begin
      Log('An untested Mac needs interactive confirmation.');
      Exit;
    end;
    Experimental := SuppressibleMsgBox(Words + #13#10#13#10 +
      'Continue with experimental setup on this Mac?', mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
    Result := Experimental;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Words, Command: String;
begin
#ifndef Test
  { /DIR=... could choose another one. Uninstall deletes all files in it. }
  if CompareText(ExpandConstant('{app}'), ExpandConstant('{autopf}\T1WinBridge')) <> 0 then begin
    Result := ExpandConstant('This program can only be in {autopf}\T1WinBridge. Start Setup without /DIR.');
    Exit;
  end;
#endif
  Prepared := True;
  WizardForm.PreparingLabel.Caption := 'This takes less than a minute.';
  WizardForm.PreparingLabel.Visible := True;
  WizardForm.PreparingLabel.Update;
  Command := 'prepare';
  if Experimental then
    Command := Command + ' --experimental';
  if not Step(ExpandConstant('{tmp}'), Command, Words) then
    Result := Words;
end;

{ Inno Setup always calls the uninstaller unins000. It finds its list of files by its own name,
  so both get a better one together. If that does not work, everything stays as it was. }
procedure NameUninstaller;
var
  Old, New: String;
  Kinds: TArrayOfString;
  I: Integer;
  Good: Boolean;
begin
  Old := ChangeFileExt(ExpandConstant('{uninstallexe}'), '');
  New := ExpandConstant('{app}\{#Remover}');
  Kinds := ['.exe', '.dat', '.msg'];
  Good := True;
  for I := 0 to 2 do
    if FileExists(Old + Kinds[I]) then
      Good := Good and CopyFile(Old + Kinds[I], New + Kinds[I], False);
#ifndef Test
  Good := Good and
    RegWriteStringValue(HKLM, '{#Entry}', 'UninstallString', '"' + New + '.exe" {#Pages}');
  { The last page is needed, so there is no quiet way for programs like winget to choose. }
  if Good then
    RegDeleteValue(HKLM, '{#Entry}', 'QuietUninstallString');
#endif
  if not Good then
    Old := New;
  Log('Not needed: ' + Old);
  for I := 0 to 2 do
    DeleteFile(Old + Kinds[I]);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    NameUninstaller;
    WizardForm.StatusLabel.Caption := 'Starting the background service. The Touch Bar can go dark for a moment.';
    Done := Step(ExpandConstant('{app}'), 'install', Problem);
    if Done then
      Problem := '';
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  { A restart also ends what other people have open. So it has to be chosen. }
  if CurPageID = wpFinished then
    WizardForm.NoRadio.Checked := True;
  if (CurPageID = wpFinished) and (Problem <> '') then begin
    WizardForm.FinishedHeadingLabel.Caption := 'Not finished';
    WizardForm.FinishedLabel.Caption := Problem + #13#10#13#10 +
      'The sign-in screen was not changed. Restart the Mac and run Setup again, or remove the ' +
      'program in Windows Settings > Apps.';
    { A hidden check box still counts. }
    WizardForm.RunList.Checked[0] := False;
    WizardForm.RunList.Visible := False;
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  if Problem <> '' then
    Result := 10
  else
    Result := 0;
end;

{ An update that stopped halfway: the service that was there goes on. }
procedure DeinitializeSetup;
var
  Words: String;
begin
  if Prepared and not Done and (Problem = '') and
    FileExists(ExpandConstant('{app}\t1winbridge.exe')) then
    Step(ExpandConstant('{app}'), 'start', Words);
end;

var
  Removed, ShutDown: Boolean;
  Words: String;
  Window: TSetupForm;
  Title, About, Body: TNewStaticText;
  Yes, No: TNewButton;

function IsWizard: Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/WIZARD') = 0 then
      Result := True;
end;

{ Opened by hand: start again, so that it looks the same as from Windows Settings. If that does
  not work, Inno Setup asks in its own way. }
function InitializeUninstall: Boolean;
var
  Code: Integer;
begin
  Result := UninstallSilent or not Exec(ExpandConstant('{uninstallexe}'), '{#Pages}', '',
    SW_SHOWNORMAL, ewNoWait, Code);
end;

function TextLike(Model: TNewStaticText; Parent: TWinControl): TNewStaticText;
begin
  Result := TNewStaticText.Create(Window);
  Result.Parent := Parent;
  Result.AutoSize := False;
  Result.WordWrap := True;
  Result.ShowAccelChar := False;
  Result.Font := Model.Font;
  Result.SetBounds(Model.Left, Model.Top, Model.Width, Model.Height);
end;

function ButtonLike(Model: TNewButton): TNewButton;
begin
  Result := TNewButton.Create(Window);
  Result.Parent := Window;
  Result.SetBounds(Model.Left, Model.Top, Model.Width, Model.Height);
end;

{ Uninstall has only the window with the progress, and closes it before the last step. This one
  looks the same, and holds the first and the last page. }
procedure MakeWindow;
var
  Model: TUninstallProgressForm;
  Head, Base: TPanel;
  Picture: TBitmapImage;
  Line: TBevel;
begin
  Model := UninstallProgressForm;
  { It wants the size before scaling. }
  Window := CreateCustomForm(Round(Model.ClientWidth * 1000.0 / ScaleX(1000)),
    Round(Model.ClientHeight * 1000.0 / ScaleY(1000)), True, True);
  Window.Caption := Model.Caption;

  Head := TPanel.Create(Window);
  Head.Parent := Window;
  Head.BevelOuter := bvNone;
  Head.ParentBackground := False;
  Head.Color := Model.MainPanel.Color;
  Head.SetBounds(0, 0, Window.ClientWidth, Model.MainPanel.Height);
  Title := TextLike(Model.PageNameLabel, Head);
  About := TextLike(Model.PageDescriptionLabel, Head);
  Picture := TBitmapImage.Create(Window);
  Picture.Parent := Head;
  Picture.BackColor := clNone;
  Picture.Stretch := True;
  Picture.Bitmap := Model.WizardSmallBitmapImage.Bitmap;
  Picture.SetBounds(Model.WizardSmallBitmapImage.Left, Model.WizardSmallBitmapImage.Top,
    Model.WizardSmallBitmapImage.Width, Model.WizardSmallBitmapImage.Height);

  Base := TPanel.Create(Window);
  Base.Parent := Window;
  Base.BevelOuter := bvNone;
  Base.ParentBackground := False;
  Base.Color := Model.InnerPage.Color;
  Base.SetBounds(0, Head.Height, Window.ClientWidth, Model.Bevel.Top - Head.Height);
  Body := TextLike(Model.StatusLabel, Base);
  Body.Left := Model.InnerNotebook.Left + Model.StatusLabel.Left;
  Body.Top := Model.InnerNotebook.Top + Model.StatusLabel.Top - Head.Height;
  Body.Height := Base.Height - Body.Top;

  Line := TBevel.Create(Window);
  Line.Parent := Window;
  Line.Shape := Model.Bevel.Shape;
  Line.SetBounds(0, Model.Bevel.Top, Window.ClientWidth, Model.Bevel.Height);
  Yes := ButtonLike(Model.CancelButton);
  Yes.ModalResult := mrOk;
  Yes.Default := True;
  No := ButtonLike(Model.CancelButton);
  No.ModalResult := mrCancel;
  No.Cancel := True;
end;

{ Shows a page, and waits for one of its buttons. }
function Ask(const Heading, Subject, Text, YesText, NoText: String): Boolean;
var
  Right: Integer;
begin
  Title.Caption := Heading;
  About.Caption := Subject;
  Body.Caption := Text;
  Yes.Caption := YesText;
  No.Caption := NoText;
  Right := No.Left + No.Width;
  No.Width := Window.CalculateButtonWidth([YesText, NoText]);
  No.Left := Right - No.Width;
  No.Visible := NoText <> '';
  Yes.Width := No.Width;
  Yes.Left := No.Left;
  if No.Visible then
    Yes.Left := No.Left - Yes.Width - ScaleX(10);
  Window.ActiveControl := Yes;
  Result := Window.ShowModal = mrOk;
end;

procedure InitializeUninstallProgressForm;
begin
  if not IsWizard then
    Exit;
  MakeWindow;
  if not Ask('Remove {#Name}?',
    'This takes Touch ID off the Windows sign-in screen.',
    'It also deletes all saved fingers and stored passwords. Everyone''s Windows password and ' +
    'PIN keep working.' + #13#10#13#10 +
    'The last step is to shut down the Mac. The Touch Bar needs that to get Apple''s own ' +
    'keys back. So save your work first.' + #13#10#13#10 +
    'Is another person signed in to Windows too? Let them save their work and sign out first.',
    'Uninstall', 'Cancel') then
    Abort;
#ifndef Test
  { Inno Setup looked before that page, and the app can be opened while it waits. }
  while CheckForMutexes('{#AppMutex}') do
    if MsgBox(FmtMessage(SetupMessage(msgUninstallAppRunningError), ['{#Name}']), mbError,
      MB_OKCANCEL) <> IDOK then
      Abort;
#endif
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then begin
    UninstallProgressForm.StatusLabel.Caption :=
      'Putting the sensor back to normal. This can take half a minute.';
    Removed := Step(ExpandConstant('{app}'), 'remove', Words);
    if (Words <> '') and not IsWizard then
      SuppressibleMsgBox(Words, mbInformation, MB_OK, IDOK);
    if IsWizard then begin
      { It may have been moved. }
      Window.CenterOnShow := False;
      Window.Left := UninstallProgressForm.Left;
      Window.Top := UninstallProgressForm.Top;
    end;
    if not Removed then begin
      if IsWizard then begin
        UninstallProgressForm.Hide;
        Ask('Not removed', 'The program is still on this PC.', Words, 'Close', '');
      end;
      Abort;
    end;
  end else if (CurUninstallStep = usPostUninstall) and IsWizard then begin
    if Words <> '' then
      Words := Words + #13#10#13#10;
    ShutDown := Ask('Removed', 'One step is left: shut down the Mac.', Words +
      'If the Touch Bar is dark now, it stays dark until the Mac was shut down completely. ' +
      'A restart is not enough.' + #13#10#13#10 +
      'Save your work before you go on. Is another person signed in to Windows too? They have ' +
      'to save their work and sign out first.' + #13#10#13#10 +
      'To do it later, choose Later. Then hold Shift while you choose Shut down in the Start ' +
      'menu.',
      'Shut down now', 'Later');
  end;
end;

{ Apple's program in the T1 draws the Touch Bar again only after the T1 lost its power. The
  ordinary Shut down of Windows is not always enough, because it only half shuts down. }
procedure DeinitializeUninstall;
var
  Code: Integer;
begin
  if not ShutDown then
    Exit;
#ifdef Test
  SaveStringToFile(GetEnv('T1WINBRIDGE_SIM') + '\calls', 'shutdown ', True);
#else
  { It does not force anything. Windows refuses while another person is signed in. }
  while not Exec(ExpandConstant('{sys}\shutdown.exe'), '/s /t 0', '', SW_HIDE,
    ewWaitUntilTerminated, Code) or (Code <> 0) do
    if MsgBox('Windows did not shut down the Mac. Is another person still signed in? Let them ' +
      'save their work and sign out, and then try again.' + #13#10#13#10 +
      'To do it later, choose Cancel. Then hold Shift while you choose Shut down in the Start ' +
      'menu.', mbError, MB_RETRYCANCEL) <> IDRETRY then
      Break;
#endif
end;
