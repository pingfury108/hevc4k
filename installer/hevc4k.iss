; HEVC4K 安装器（Inno Setup 6）
;
; 为什么不用 MSIX：MSIX 会把写进 HKCR\MediaFoundation\Transforms 的注册表项
; 虚拟化到包内，别的进程（电影和电视、你的播放器）根本看不到这个解码器。
;
; 默认每用户安装（不弹 UAC），也允许用户选"为所有用户安装"。

#define AppName "HEVC4K"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define Ctl "hevc4kctl.exe"

[Setup]
AppId={{9D6C1E51-5E2B-4C43-9C0E-6D2A1F0B7C31}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=HEVC4K
DefaultDirName={autopf}\HEVC4K
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; 默认每用户：不弹 UAC
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=out
OutputBaseFilename=hevc4k-setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
; 卸载/升级时能关掉占用 DLL 的程序（对应需求 R9）
CloseApplications=yes
RestartApplications=no
UninstallDisplayName={#AppName} HEVC 解码器
VersionInfoVersion={#AppVersion}

[Languages]
Name: "zh"; MessagesFile: "compiler:Default.isl"

[Files]
; 64 位主程序 + 64 位 FFmpeg（dist 根），以及 32 位那一套（dist\x86）
Source: "..\dist\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
; 自检用样片（3 秒 1080p HEVC）
Source: "sample\sample1080p.mp4"; DestDir: "{app}\sample"; Flags: ignoreversion
; 安装前的共存检测需要一份 ctl
Source: "..\dist\{#Ctl}"; DestDir: "{tmp}"; Flags: dontcopy

[Run]
; 两套都注册：64 位进程看 64 位视图，32 位进程看 32 位视图（对应需求 R4）
Filename: "{app}\{#Ctl}"; Parameters: "register {code:GetRegisterArgs}"; \
    Flags: runhidden waituntilterminated; StatusMsg: "注册 64 位解码器（当前用户）"
Filename: "{app}\x86\{#Ctl}"; Parameters: "register {code:GetRegisterArgs}"; \
    Flags: runhidden waituntilterminated; StatusMsg: "注册 32 位解码器（当前用户）"
; 装完跑一次自检，把结果窗口留给用户看
Filename: "{app}\{#Ctl}"; Parameters: "verify ""{app}\sample\sample1080p.mp4"" --frames 10"; \
    Description: "运行自检：解一段 3 秒 1080p HEVC 样片"; \
    Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\{#Ctl}"; Parameters: "unregister"; Flags: runhidden waituntilterminated; \
    RunOnceId: "unreg64"
Filename: "{app}\x86\{#Ctl}"; Parameters: "unregister"; Flags: runhidden waituntilterminated; \
    RunOnceId: "unreg32"

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Code]
function ForceRequested(): Boolean;
var
  i: Integer;
begin
  Result := False;
  for i := 1 to ParamCount do
  begin
    if CompareText(ParamStr(i), '/FORCE') = 0 then
      Result := True;
  end;
end;

function GetRegisterArgs(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := '--machine'
  else
    Result := '';
end;

{ 共存检测（需求 §7.2）：已有别的 HEVC 解码器时默认不装 }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  Ctl: String;
begin
  Result := '';
  ExtractTemporaryFile('{#Ctl}');
  Ctl := ExpandConstant('{tmp}\{#Ctl}');
  if not ForceRequested then
  begin
    if Exec(Ctl, 'probe --exit-code', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    begin
      if ResultCode = 3 then
        Result :=
          '检测到系统里已经有其它 HEVC 解码器（很可能是微软商店的「HEVC 视频扩展」）。' +
          Chr(13) + Chr(10) + Chr(13) + Chr(10) +
          '本安装程序默认不覆盖它。如果你确定要用 HEVC4K，' +
          '请带 /FORCE 参数重新运行安装程序。'
      else if ResultCode <> 0 then
        Result := '共存检测失败（退出码 ' + IntToStr(ResultCode) + '）。';
    end;
  end;
end;
