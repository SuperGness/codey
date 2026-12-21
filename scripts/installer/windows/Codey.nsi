Unicode true

!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.1.0"
!endif

!ifndef PROJECT_ROOT
  !define PROJECT_ROOT "..\..\.."
!endif
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Codey"
!define APPCOMPAT_LAYERS_KEY "Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers"

Name "Codey"
OutFile "${PROJECT_ROOT}\dist\windows\Codey-${VERSION}-windows-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Codey"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
Icon "${PROJECT_ROOT}\backend\icons\Codey.ico"

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

!macro RemoveRetiredFileTools
  Delete /REBOOTOK "$INSTDIR\codey-fastctx.exe"
  Delete "$INSTDIR\licenses\FastCtx\LICENSE-APACHE"
  Delete "$INSTDIR\licenses\FastCtx\NOTICE"
  RMDir "$INSTDIR\licenses\FastCtx"
  DeleteRegValue HKCU "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\codey-fastctx.exe"
  DeleteRegValue HKLM "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\codey-fastctx.exe"
  ClearErrors
!macroend

; 旧版 Codey 安装器总会同时安装这两份 Olem 声明，可据此识别其管理的遗留文件。
; 仅在两份声明都存在时清理，避免碰触用户自行放入安装目录的 olem.exe。
!macro RemoveBundledOlemIfManaged suffix
  IfFileExists "$INSTDIR\licenses\Olem\LICENSE" 0 ${suffix}_done
  IfFileExists "$INSTDIR\licenses\Olem\THIRD_PARTY_NOTICES.md" 0 ${suffix}_done
  Delete /REBOOTOK "$INSTDIR\olem.exe"
  Delete "$INSTDIR\licenses\Olem\LICENSE"
  Delete "$INSTDIR\licenses\Olem\THIRD_PARTY_NOTICES.md"
  RMDir "$INSTDIR\licenses\Olem"
${suffix}_done:
!macroend

Section "Codey" SEC_CODEY
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; 共享后台进程可能仍在使用旧文件。先在同一卷中暂存 Codey，失败时恢复旧版。
  ClearErrors
  GetTempFileName $0 "$INSTDIR"
  IfErrors failed
  Delete "$0"
  CreateDirectory "$0"
  IfErrors failed
  SetOutPath "$0"
  IfErrors cleanup
  SetOverwrite try
  File "/oname=Codey.exe" "${PROJECT_ROOT}\target\release\codey.exe"
  IfErrors cleanup
  SetOverwrite on
  SetOutPath "$INSTDIR"
  IfFileExists "$0\Codey.exe" 0 cleanup
  IfFileExists "$INSTDIR\Codey.exe" 0 install_codey
  Rename "$INSTDIR\Codey.exe" "$0\previous-Codey.exe"
  IfErrors cleanup
install_codey:
  Rename "$0\Codey.exe" "$INSTDIR\Codey.exe"
  IfErrors 0 installed
  IfFileExists "$0\previous-Codey.exe" 0 cleanup
  Rename "$0\previous-Codey.exe" "$INSTDIR\Codey.exe"
cleanup:
  SetOutPath "$INSTDIR"
  Delete "$0\Codey.exe"
  RMDir "$0"
failed:
  SetErrorLevel 1
  Abort "无法更新 Codey，请关闭占用安装文件的程序后重试。"
installed:
  Delete /REBOOTOK "$0\previous-Codey.exe"
  RMDir /REBOOTOK "$0"
  !insertmacro RemoveRetiredFileTools
  !insertmacro RemoveBundledOlemIfManaged upgrade
  File "${PROJECT_ROOT}\README.md"
  File "${PROJECT_ROOT}\LICENSE"
  File "${PROJECT_ROOT}\THIRD_PARTY_NOTICES.md"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Codey"
  Delete "$SMPROGRAMS\Codey\Codey.lnk"
  Delete "$SMPROGRAMS\Codey\Uninstall Codey.lnk"
  CreateShortcut "$SMPROGRAMS\Codey\Codey.lnk" "$INSTDIR\Codey.exe" "" "$INSTDIR\Codey.exe" 0
  CreateShortcut "$SMPROGRAMS\Codey\Uninstall Codey.lnk" "$INSTDIR\Uninstall.exe"

  DeleteRegValue HKCU "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\Codey.exe"
  DeleteRegValue HKLM "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\Codey.exe"
  ClearErrors

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Codey"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\Codey.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ; 更新助手在安装结束后读回这个标记，确认文件真的落到了目标目录：
  ; 静默安装失败时 NSIS 往往仍以 0 退出，只看退出码会把"装到别处/没换文件"
  ; 误判为成功。
  FileOpen $0 "$INSTDIR\version.txt" w
  FileWrite $0 "${VERSION}$\r$\n"
  FileClose $0
SectionEnd

Section "Desktop shortcut" SEC_DESKTOP
  Delete "$DESKTOP\Codey.lnk"
  CreateShortcut "$DESKTOP\Codey.lnk" "$INSTDIR\Codey.exe" "" "$INSTDIR\Codey.exe" 0
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\Codey.lnk"
  Delete "$SMPROGRAMS\Codey\Codey.lnk"
  Delete "$SMPROGRAMS\Codey\Uninstall Codey.lnk"
  RMDir "$SMPROGRAMS\Codey"
  DeleteRegValue HKCU "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\Codey.exe"
  DeleteRegValue HKLM "${APPCOMPAT_LAYERS_KEY}" "$INSTDIR\Codey.exe"
  ClearErrors
  Delete "$INSTDIR\Codey.exe"
  !insertmacro RemoveRetiredFileTools
  !insertmacro RemoveBundledOlemIfManaged uninstall
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  Delete "$INSTDIR\version.txt"
  Delete "$INSTDIR\licenses\ComputerUse\LICENSE"
  RMDir "$INSTDIR\licenses\ComputerUse"
  RMDir "$INSTDIR\licenses"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
