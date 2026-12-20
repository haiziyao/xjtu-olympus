; Keep startup settings on upgrades. Do not remove another installation's Run value.
!macro NSIS_HOOK_PREUNINSTALL
  ${IfNot} $UpdateMode = 1
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "cn.xjtu.hub.charon.desktop"
    ${If} $0 == '"$INSTDIR\${MAINBINARYNAME}.exe" --autostart'
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "cn.xjtu.hub.charon.desktop"
    ${EndIf}
  ${EndIf}
!macroend
