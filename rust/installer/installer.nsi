; DeepNode Download Manager kurulumu.
;
; Electron sürümüyle (electron-builder) aynı kayıt kimliğini kullanır: eski sürüm bunu normal bir
; güncelleme olarak indirip "/S --force-run" ile çalıştırabilir. Kurulu kopya neredeyse oraya,
; hangi kapsamdaysa (bu kullanıcı / tüm kullanıcılar) o kapsamda kurar.
;
; Klasörler topluca silinmez: Electron sürümünü kendi kaldırıcısı temizler, bu sürüm yalnız
; kurduğu dosyaları adlarıyla siler (package.ps1'in ürettiği files.nsh).

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "shortcut.nsh"
!include "${FILES}"

!ifndef NAME
  !define NAME "DeepNode Download Manager"
  !define GUID "d22f7d02-537b-5962-8a97-025122464fad"
!endif
!define EXE "${NAME}.exe"
; app/src/win.rs içindeki APP_ID ile aynı
!define APP_ID "com.deepnode.app"
!ifndef UNINSTALLER
  !define UNINSTALLER "Uninstall DeepNode Download Manager.exe"
!endif
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${GUID}"
!define INSTALL_KEY "Software\${GUID}"

Name "${NAME}"
OutFile "${OUT}"
InstallDir ""
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64
BrandingText "DeepNode Studios"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "FileDescription" "${NAME} Setup"
VIAddVersionKey "CompanyName" "DeepNode Studios"
VIAddVersionKey "LegalCopyright" "DeepNode Studios"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_ICON "..\app\assets\icon.ico"
!define MUI_UNICON "..\app\assets\icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION StartApp
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Turkish"
!insertmacro MUI_LANGUAGE "Spanish"
!insertmacro MUI_LANGUAGE "PortugueseBR"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Arabic"
!insertmacro MUI_LANGUAGE "Hindi"
!insertmacro MUI_LANGUAGE "Indonesian"
!insertmacro MUI_LANGUAGE "Vietnamese"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "Korean"

Var AllUsers
Var Previous ; bu kurulumdan önceki klasör; ilk kurulumda boş

!macro UseScope
  ${If} $AllUsers == 1
    SetShellVarContext all
  ${Else}
    SetShellVarContext current
  ${EndIf}
!macroend

; Tüm kullanıcılar için kurulu kopya yönetici izni ister: kurulum kendini yükselterek yeniden açar.
!macro Elevate
  UserInfo::GetAccountType
  Pop $0
  ${If} $AllUsers == 1
  ${AndIf} $0 != "Admin"
    ${GetParameters} $1
    ClearErrors
    ExecShell "runas" "$EXEPATH" "$1"
    ${If} ${Errors}
      SetErrorLevel 1223 ; kullanıcı izin vermedi
    ${EndIf}
    Quit
  ${EndIf}
!macroend

; Kendiliğinden kapanmasını bekler, kapanmazsa kapatır. Süren indirmeler açılışta devam eder.
!macro CloseApp
  StrCpy $R1 0
  ${Do}
    ; CSV: tablo görünümü adı 25 harfte keser, uygulama açıkken de bulunamazdı
    nsExec::ExecToStack 'cmd /c tasklist /FO CSV /NH /FI "IMAGENAME eq ${EXE}" | find /I "${EXE}"'
    Pop $R0
    Pop $R2
    ${If} $R0 != 0
      ${ExitDo}
    ${EndIf}
    IntOp $R1 $R1 + 1
    ${If} $R1 > 6
      nsExec::Exec 'taskkill /F /T /IM "${EXE}"'
      Pop $R0
    ${EndIf}
    Sleep 700
  ${LoopUntil} $R1 > 20
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "64-bit Windows is required."
    Quit
  ${EndIf}
  SetRegView 64
  StrCpy $AllUsers 0
  ReadRegStr $2 HKCU "${INSTALL_KEY}" "InstallLocation"
  ${If} $2 == ""
    ReadRegStr $2 HKLM "${INSTALL_KEY}" "InstallLocation"
    ${If} $2 != ""
      StrCpy $AllUsers 1
    ${EndIf}
  ${EndIf}
  !insertmacro Elevate
  ${If} $INSTDIR == ""
    StrCpy $INSTDIR $2
  ${EndIf}
  ${If} $INSTDIR == ""
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\${NAME}"
  ${EndIf}
  !insertmacro UseScope
FunctionEnd

Function StartApp
  ; Yönetici olarak kurulsa da uygulama normal kullanıcıyla açılsın
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${EXE}"'
FunctionEnd

Section
  SetRegView 64
  !insertmacro CloseApp

  ; Electron'un kaldırıcısı bu kaydı siler: önceden okunur
  ReadRegStr $Previous SHCTX "${INSTALL_KEY}" "InstallLocation"

  ; Electron sürümü: kendi kaldırıcısı temizler; bu seçeneklerle verileri ve kısayolları korur.
  ${If} ${FileExists} "$INSTDIR\resources\app\package.json"
  ${AndIf} ${FileExists} "$INSTDIR\${UNINSTALLER}"
    StrCpy $3 "/currentuser"
    ${If} $AllUsers == 1
      StrCpy $3 "/allusers"
    ${EndIf}
    ; Kaldırıcı dışarıdan çalışmalı: kendi klasöründeyken kendini kilitli bulup her şeyi geri koyar
    InitPluginsDir
    CopyFiles /SILENT "$INSTDIR\${UNINSTALLER}" "$PLUGINSDIR\eski-kaldirici.exe"
    ; Başka bir dosya o an kilitliyse (antivirüs, kapanmakta olan uygulama) yeniden denenir. Hiç
    ; olmazsa yeni sürüm yine de üstüne kurulur, yalnız eski dosyalar yer kaplar
    StrCpy $R1 0
    ${Do}
      ExecWait '"$PLUGINSDIR\eski-kaldirici.exe" /S /KEEP_APP_DATA $3 --keep-shortcuts --updated _?=$INSTDIR' $0
      DetailPrint "Electron: $0"
      IntOp $R1 $R1 + 1
      ${IfNot} ${FileExists} "$INSTDIR\resources\app\package.json"
      ${OrIf} $R1 >= 3
        ${ExitDo}
      ${EndIf}
      Sleep 1500
    ${Loop}
  ${EndIf}

  SetOutPath "$INSTDIR"
  File "/oname=${EXE}" "${BINARY}"
  File "..\app\assets\icon.png"
  File "..\..\LICENSE"
  SetOutPath "$INSTDIR\bin"
  File "..\..\bin\yt-dlp.exe"
  File "..\..\bin\ffmpeg.exe"
  !insertmacro InstallExtension
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\${UNINSTALLER}"

  ; Güncellemede kullanıcının sildiği masaüstü kısayolu geri gelmesin
  CreateShortcut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\${EXE}"
  !insertmacro SetShortcutId "$SMPROGRAMS\${NAME}.lnk" "${APP_ID}"
  ${If} $Previous == ""
  ${OrIf} ${FileExists} "$DESKTOP\${NAME}.lnk"
    CreateShortcut "$DESKTOP\${NAME}.lnk" "$INSTDIR\${EXE}"
    !insertmacro SetShortcutId "$DESKTOP\${NAME}.lnk" "${APP_ID}"
  ${EndIf}

  WriteRegStr SHCTX "${INSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${INSTALL_KEY}" "ShortcutName" "${NAME}"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayName" "${NAME}"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "Publisher" "DeepNode Studios"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\${UNINSTALLER}"'
  WriteRegStr SHCTX "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\${UNINSTALLER}" /S'
  WriteRegDWORD SHCTX "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD SHCTX "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD SHCTX "${UNINSTALL_KEY}" "EstimatedSize" "$0"
SectionEnd

Function .onInstSuccess
  ${If} ${Silent}
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "--force-run" $1
    ${IfNot} ${Errors}
      Call StartApp
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  SetRegView 64
  StrCpy $AllUsers 0
  ReadRegStr $0 HKLM "${INSTALL_KEY}" "InstallLocation"
  ${If} $0 == $INSTDIR
    StrCpy $AllUsers 1
  ${EndIf}
  !insertmacro Elevate
  !insertmacro UseScope
FunctionEnd

; İndirme listesi ve ayarlar (~/.deepnode) silinmez: yeniden kurunca kaldığı yerden sürer.
Section "Uninstall"
  SetRegView 64
  ${IfNot} ${FileExists} "$INSTDIR\${EXE}"
    Abort
  ${EndIf}
  !insertmacro CloseApp
  !insertmacro RemoveExtension
  Delete "$INSTDIR\bin\yt-dlp.exe"
  Delete "$INSTDIR\bin\ffmpeg.exe"
  RMDir "$INSTDIR\bin" ; yalnız boşsa silinir
  Delete "$INSTDIR\icon.png"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\${UNINSTALLER}"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${NAME}.lnk"
  Delete "$DESKTOP\${NAME}.lnk"
  DeleteRegKey SHCTX "${UNINSTALL_KEY}"
  DeleteRegKey SHCTX "${INSTALL_KEY}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${NAME}"
  !ifndef TEST
    DeleteRegKey HKCU "Software\Classes\deepnode"
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\com.deepnode.app"
  !endif
SectionEnd
