; *** Inno Setup 6.5.0+ Simplified Chinese messages (Loupe curated) ***
; UTF-8 with BOM recommended by Inno Setup; we save UTF-8 with BOM via build step or directly.

[LangOptions]
LanguageName=简体中文
LanguageID=$0804
LanguageCodePage=936
DialogFontName=Microsoft YaHei UI
DialogFontSize=9
WelcomeFontName=Microsoft YaHei UI
WelcomeFontSize=15

[Messages]

; *** Application titles
SetupAppTitle=安装向导
SetupWindowTitle=%1 安装向导
UninstallAppTitle=卸载
UninstallAppFullTitle=卸载 %1

; *** Misc. common
InformationTitle=提示
ConfirmTitle=确认
ErrorTitle=错误

; *** SetupLdr messages
SetupLdrStartupMessage=即将安装 %1，是否继续？
LdrCannotCreateTemp=无法创建临时文件，安装已中止
LdrCannotExecTemp=无法在临时目录中运行文件，安装已中止
HelpTextNote=

; *** Startup error messages
LastErrorMessage=%1。%n%n错误 %2：%3
SetupFileMissing=安装目录缺少文件 %1。请修正问题或重新获取安装包。
SetupFileCorrupt=安装文件已损坏，请重新获取安装包。
SetupFileCorruptOrWrongVer=安装文件已损坏，或与当前安装程序版本不兼容，请重新获取安装包。
InvalidParameter=命令行包含无效参数：%n%n%1
SetupAlreadyRunning=安装程序已在运行中。
WindowsVersionNotSupported=此程序不支持当前电脑的 Windows 版本。
WindowsServicePackRequired=此程序需要 %1 Service Pack %2 或更高版本。
NotOnThisPlatform=此程序无法在 %1 上运行。
OnlyOnThisPlatform=此程序必须在 %1 上运行。
OnlyOnTheseArchitectures=此程序仅支持以下处理器架构的 Windows 系统：%n%n%1
WinVersionTooLowError=此程序需要 %1 %2 或更高版本。
WinVersionTooHighError=此程序无法在 %1 %2 或更高版本上安装。
AdminPrivilegesRequired=安装此程序需要管理员权限。
PowerUserPrivilegesRequired=安装此程序需要管理员或 Power Users 权限。
SetupAppRunningError=检测到 %1 正在运行。%n%n请先关闭它，再点击「确定」继续，或点击「取消」退出。
UninstallAppRunningError=检测到 %1 正在运行。%n%n请先关闭它，再点击「确定」继续，或点击「取消」退出。

; *** Startup questions
PrivilegesRequiredOverrideTitle=选择安装范围
PrivilegesRequiredOverrideInstruction=选择安装方式
PrivilegesRequiredOverrideText1=%1 可以为所有用户安装（需要管理员权限），也可以仅为当前用户安装。
PrivilegesRequiredOverrideText2=%1 可以仅为当前用户安装，也可以为所有用户安装（需要管理员权限）。
PrivilegesRequiredOverrideAllUsers=为所有用户安装(&A)
PrivilegesRequiredOverrideAllUsersRecommended=为所有用户安装（推荐）(&A)
PrivilegesRequiredOverrideCurrentUser=仅为当前用户安装(&M)
PrivilegesRequiredOverrideCurrentUserRecommended=仅为当前用户安装（推荐）(&M)

; *** Misc. errors
ErrorCreatingDir=无法创建目录「%1」
ErrorTooManyFilesInDir=无法在目录「%1」中创建文件，目录内文件过多

; *** Setup common messages
ExitSetupTitle=退出安装
ExitSetupMessage=安装尚未完成。如果现在退出，程序将不会被安装。%n%n您可以随时重新运行安装程序。确定要退出吗？
AboutSetupMenuItem=关于安装程序(&A)...
AboutSetupTitle=关于安装程序
AboutSetupMessage=%1 版本 %2%n%3%n%n%1 主页：%n%4
AboutSetupNote=
TranslatorNote=

; *** Buttons
ButtonBack=上一步(&B)
ButtonNext=下一步(&N)
ButtonInstall=立即安装(&I)
ButtonOK=确定
ButtonCancel=取消
ButtonYes=是(&Y)
ButtonYesToAll=全部为是(&A)
ButtonNo=否(&N)
ButtonNoToAll=全部为否(&O)
ButtonFinish=完成(&F)
ButtonBrowse=浏览(&R)...
ButtonWizardBrowse=更改位置(&R)...
ButtonNewFolder=新建文件夹(&M)

; *** "Select Language" dialog messages
SelectLanguageTitle=选择安装语言
SelectLanguageLabel=请选择安装过程中使用的语言。

; *** Common wizard text
ClickNext=点击「下一步」继续，或点击「取消」退出安装。
BeveledLabel=
BrowseDialogTitle=选择文件夹
BrowseDialogLabel=请在下方列表中选择一个文件夹，然后点击「确定」。
NewFolderName=新建文件夹

; *** "Welcome" wizard page
WelcomeLabel1=欢迎安装 [name]
WelcomeLabel2=即将把 [name/ver] 安装到您的电脑中。%n%n核心截图、标注、贴图与录屏开箱即用；离线 OCR 模型与推理运行库可在安装后按需通过 scripts\install-models.ps1 获取。

; *** "Password" wizard page
WizardPassword=密码
PasswordLabel1=此安装包受密码保护。
PasswordLabel3=请输入密码，然后点击「下一步」继续（区分大小写）。
PasswordEditLabel=密码(&P)：
IncorrectPassword=密码不正确，请重新输入。

; *** "License Agreement" wizard page
WizardLicense=许可协议
LicenseLabel=继续前请阅读以下重要信息。
LicenseLabel3=请阅读以下许可协议。您必须接受协议条款才能继续安装。
LicenseAccepted=我同意此协议(&A)
LicenseNotAccepted=我不同意此协议(&D)

; *** "Information" wizard pages
WizardInfoBefore=安装说明
InfoBeforeLabel=继续前请阅读以下信息。
InfoBeforeClickLabel=阅读完成后，点击「下一步」继续安装。
WizardInfoAfter=使用提示
InfoAfterLabel=继续前请阅读以下信息。
InfoAfterClickLabel=点击「下一步」继续。

; *** "User Information" wizard page
WizardUserInfo=用户信息
UserInfoDesc=请输入您的信息。
UserInfoName=用户名(&U)：
UserInfoOrg=组织(&O)：
UserInfoSerial=序列号(&S)：
UserInfoNameRequired=必须输入用户名。

; *** "Select Destination Location" wizard page
WizardSelectDir=选择安装位置
SelectDirDesc=您希望将 [name] 安装到哪里？
SelectDirLabel3=已为您自动推荐合适的安装位置，您也可以点击右侧按钮自行更换。
SelectDirBrowseLabel=确认路径无误后，点击「下一步」继续。
DiskSpaceGBLabel=至少需要 [gb] GB 可用磁盘空间。
DiskSpaceMBLabel=至少需要 [mb] MB 可用磁盘空间。
CannotInstallToNetworkDrive=无法安装到网络驱动器。
CannotInstallToUNCPath=无法安装到网络共享（UNC）路径。
InvalidPath=请输入包含盘符的完整路径，例如：%n%nC:\Users\YourName\AppData\Local\Programs\Loupe
InvalidDrive=所选驱动器不存在或无法访问，请重新选择。
DiskSpaceWarningTitle=磁盘空间不足
DiskSpaceWarning=安装至少需要 %1 KB 可用空间，但所选磁盘仅剩 %2 KB。%n%n仍要继续吗？
DirNameTooLong=文件夹名称或路径过长。
InvalidDirName=文件夹名称无效。
BadDirName32=文件夹名称不能包含以下字符：%n%n%1
DirExistsTitle=文件夹已存在
DirExists=文件夹：%n%n%1%n%n已经存在。是否仍要安装到此目录（原有配置会保留）？
DirDoesntExistTitle=文件夹不存在
DirDoesntExist=文件夹：%n%n%1%n%n尚不存在，是否自动创建？

; *** "Select Components" wizard page
WizardSelectComponents=选择组件
SelectComponentsDesc=需要安装哪些组件？
SelectComponentsLabel2=请勾选需要安装的组件，完成后点击「下一步」。
FullInstallation=完整安装
CompactInstallation=精简安装
CustomInstallation=自定义安装
NoUninstallWarningTitle=组件已存在
NoUninstallWarning=检测到电脑中已安装以下组件：%n%n%1%n%n取消勾选不会将其卸载，是否继续？
ComponentSize1=%1 KB
ComponentSize2=%1 MB
ComponentsDiskSpaceGBLabel=当前选择至少需要 [gb] GB 磁盘空间。
ComponentsDiskSpaceMBLabel=当前选择至少需要 [mb] MB 磁盘空间。

; *** "Select Additional Tasks" wizard page
WizardSelectTasks=安装选项
SelectTasksDesc=按您的习惯微调快捷方式与启动设置
SelectTasksLabel2=已为您默认勾选常用选项，确认后点击「立即安装」即可开始。

; *** "Select Start Menu Folder" wizard page
WizardSelectProgramGroup=选择开始菜单文件夹
SelectStartMenuFolderDesc=快捷方式应放在开始菜单的哪个位置？
SelectStartMenuFolderLabel3=安装程序将在以下开始菜单文件夹中创建快捷方式。
SelectStartMenuFolderBrowseLabel=点击「下一步」继续，或点击「浏览」选择其他文件夹。
MustEnterGroupName=必须输入文件夹名称。
GroupNameTooLong=文件夹名称或路径过长。
InvalidGroupName=文件夹名称无效。
BadGroupName=文件夹名称不能包含以下字符：%n%n%1
NoProgramGroupCheck2=不创建开始菜单文件夹(&D)

; *** "Ready to Install" wizard page
WizardReady=准备安装
ReadyLabel1=一切准备就绪，即将把 [name] 安装到您的电脑中。
ReadyLabel2a=点击「立即安装」开始安装，或点击「上一步」修改设置。
ReadyLabel2b=点击「立即安装」开始安装。
ReadyMemoUserInfo=用户信息：
ReadyMemoDir=安装位置：
ReadyMemoType=安装类型：
ReadyMemoComponents=已选组件：
ReadyMemoGroup=开始菜单文件夹：
ReadyMemoTasks=附加选项：

; *** TDownloadWizardPage wizard page and DownloadTemporaryFile
DownloadingLabel2=正在下载文件...
ButtonStopDownload=停止下载(&S)
StopDownload=确定要停止下载吗？
ErrorDownloadAborted=下载已中止
ErrorDownloadFailed=下载失败：%1 %2
ErrorDownloadSizeFailed=获取文件大小失败：%1 %2
ErrorProgress=进度异常：%1 / %2
ErrorFileSize=文件大小不匹配：预期 %1，实际 %2

; *** TExtractionWizardPage wizard page and ExtractArchive
ExtractingLabel=正在解压文件...
ButtonStopExtraction=停止解压(&S)
StopExtraction=确定要停止解压吗？
ErrorExtractionAborted=解压已中止
ErrorExtractionFailed=解压失败：%1

; *** Archive extraction failure details
ArchiveIncorrectPassword=密码不正确
ArchiveIsCorrupted=压缩包已损坏
ArchiveUnsupportedFormat=不支持的压缩格式

; *** "Preparing to Install" wizard page
WizardPreparing=准备安装
PreparingDesc=正在准备将 [name] 安装到您的电脑...
PreviousInstallNotCompleted=上一次安装或卸载尚未完成，需要重启电脑。%n%n重启后请重新运行安装程序。
CannotContinue=无法继续安装，请点击「取消」退出。
ApplicationsFound=以下程序正在使用需要更新的文件，建议允许安装程序自动关闭它们。
ApplicationsFound2=以下程序正在使用需要更新的文件，建议允许安装程序自动关闭它们，安装完成后将尝试重新启动。
CloseApplications=自动关闭这些程序(&A)
DontCloseApplications=不关闭这些程序(&D)
ErrorCloseApplications=无法自动关闭所有相关程序，建议先手动关闭后再继续。
PrepareToInstallNeedsRestart=需要重启电脑后才能继续安装 [name]。%n%n是否立即重启？

; *** "Installing" wizard page
WizardInstalling=正在安装
InstallingLabel=正在将 [name] 写入您的电脑，请稍候...

; *** "Setup Completed" wizard page
FinishedHeadingLabel=[name] 安装完成
FinishedLabelNoIcons=[name] 已安装到您的电脑。
FinishedLabel=[name] 已准备就绪。启动后会在右下角系统托盘常驻，随时按下快捷键即可截图、贴图或识别文字。
ClickFinish=点击「完成」退出安装向导。
FinishedRestartLabel=需要重启电脑才能完成 [name] 的安装，是否立即重启？
FinishedRestartMessage=需要重启电脑才能完成 [name] 的安装。%n%n是否立即重启？
ShowReadmeCheck=查看使用说明
YesRadio=立即重启电脑(&Y)
NoRadio=稍后手动重启(&N)
RunEntryExec=立即启动 %1
RunEntryShellExec=查看 %1

; *** "Setup Needs the Next Disk" stuff
ChangeDiskTitle=需要下一张磁盘
SelectDiskLabel2=请插入磁盘 %1 并点击「确定」。%n%n若文件位于其他目录，请输入路径或点击「浏览」。
PathLabel=路径(&P)：
FileNotInDir2=在「%2」中找不到文件「%1」，请选择正确的路径。
SelectDirectoryLabel=请指定下一张磁盘的位置。

; *** Installation phase messages
SetupAborted=安装未能完成。%n%n请解决问题后重新运行安装程序。
AbortRetryIgnoreSelectAction=请选择操作
AbortRetryIgnoreRetry=重试(&T)
AbortRetryIgnoreIgnore=忽略并继续(&I)
AbortRetryIgnoreCancel=取消安装
RetryCancelSelectAction=请选择操作
RetryCancelRetry=重试(&T)
RetryCancelCancel=取消

; *** Installation status messages
StatusClosingApplications=正在关闭运行中的程序...
StatusCreateDirs=正在创建目录...
StatusExtractFiles=正在释放程序与许可文件...
StatusDownloadFiles=正在下载文件...
StatusCreateIcons=正在创建快捷方式...
StatusCreateIniEntries=正在写入配置...
StatusCreateRegistryEntries=正在注册应用信息...
StatusRegisterFiles=正在注册组件...
StatusSavingUninstall=正在写入卸载信息...
StatusRunProgram=正在完成最后配置...
StatusRestartingApplications=正在重新启动程序...
StatusRollback=正在撤销更改...

; *** Misc. errors
ErrorInternal2=内部错误：%1
ErrorFunctionFailedNoCode=%1 失败
ErrorFunctionFailed=%1 失败，错误码 %2
ErrorFunctionFailedWithMessage=%1 失败，错误码 %2。%n%3
ErrorExecutingProgram=无法启动文件：%n%1

; *** Registry errors
ErrorRegOpenKey=打开注册表项失败：%n%1\%2
ErrorRegCreateKey=创建注册表项失败：%n%1\%2
ErrorRegWriteKey=写入注册表项失败：%n%1\%2

; *** INI errors
ErrorIniEntry=写入 INI 文件「%1」失败。

; *** File copying errors
FileAbortRetryIgnoreSkipNotRecommended=跳过此文件（不推荐）(&S)
FileAbortRetryIgnoreIgnoreNotRecommended=忽略错误并继续（不推荐）(&I)
SourceIsCorrupted=源文件已损坏
SourceDoesntExist=源文件「%1」不存在
SourceVerificationFailed=源文件校验失败：%1
VerificationSignatureDoesntExist=签名文件「%1」不存在
VerificationSignatureInvalid=签名文件「%1」无效
VerificationKeyNotFound=签名文件「%1」使用了未知密钥
VerificationFileNameIncorrect=文件名不匹配
VerificationFileTagIncorrect=文件标签不匹配
VerificationFileSizeIncorrect=文件大小不匹配
VerificationFileHashIncorrect=文件哈希不匹配
ExistingFileReadOnly2=现有文件为只读属性，无法覆盖。
ExistingFileReadOnlyRetry=移除只读属性并重试(&R)
ExistingFileReadOnlyKeepExisting=保留现有文件(&K)
ErrorReadingExistingDest=读取目标文件时出错：
FileExistsSelectAction=请选择操作
FileExists2=目标文件已存在。
FileExistsOverwriteExisting=覆盖现有文件(&O)
FileExistsKeepExisting=保留现有文件(&K)
FileExistsOverwriteOrKeepAll=后续冲突均执行相同操作(&D)
ExistingFileNewerSelectAction=请选择操作
ExistingFileNewer2=目标文件比安装包中的版本更新。
ExistingFileNewerOverwriteExisting=覆盖现有文件(&O)
ExistingFileNewerKeepExisting=保留现有文件（推荐）(&K)
ExistingFileNewerOverwriteOrKeepAll=后续冲突均执行相同操作(&D)
ErrorChangingAttr=修改文件属性时出错：
ErrorCreatingTemp=在目标目录创建临时文件时出错：
ErrorReadingSource=读取源文件时出错：
ErrorCopying=复制文件时出错：
ErrorDownloading=下载文件时出错：
ErrorExtracting=解压文件时出错：
ErrorReplacingExistingFile=替换现有文件时出错：
ErrorRestartReplace=重启替换登记失败：
ErrorRenamingTemp=重命名临时文件时出错：
ErrorRegisterServer=注册 DLL/OCX 失败：%1
ErrorRegSvr32Failed=RegSvr32 执行失败，退出码 %1
ErrorRegisterTypeLib=注册类型库失败：%1

; *** Uninstall display name markings
UninstallDisplayNameMark=%1 (%2)
UninstallDisplayNameMarks=%1 (%2, %3)
UninstallDisplayNameMark32Bit=32 位
UninstallDisplayNameMark64Bit=64 位
UninstallDisplayNameMarkAllUsers=所有用户
UninstallDisplayNameMarkCurrentUser=当前用户

; *** Post-installation errors
ErrorOpeningReadme=打开说明文件时出错。
ErrorRestartingComputer=无法自动重启电脑，请手动重启。

; *** Uninstaller messages
UninstallNotFound=找不到文件「%1」，无法卸载。
UninstallOpenError=无法打开文件「%1」，无法卸载
UninstallUnsupportedVer=卸载日志「%1」格式不受支持，无法卸载
UninstallUnknownEntry=卸载日志中存在未知条目（%1）
ConfirmUninstall=确定要从电脑中卸载 %1 吗？
UninstallOnlyOnWin64=只能在 64 位 Windows 上卸载此程序。
OnlyAdminCanUninstall=需要管理员权限才能卸载此程序。
UninstallStatusLabel=正在卸载 %1，请稍候...
UninstalledAll=%1 已成功卸载。
UninstalledMost=%1 卸载完成。%n%n部分文件未能自动移除，可稍后手动清理。
UninstalledAndNeedsRestart=需要重启电脑才能彻底完成 %1 的卸载。%n%n是否立即重启？
UninstallDataCorrupted=「%1」文件已损坏，无法卸载

; *** Uninstallation phase messages
ConfirmDeleteSharedFileTitle=删除共享文件？
ConfirmDeleteSharedFile2=系统显示以下共享文件已不再被其他程序使用，是否删除？%n%n如果不确定，建议选择「否」予以保留。
SharedFileNameLabel=文件名：
SharedFileLocationLabel=位置：
WizardUninstalling=正在卸载
StatusUninstalling=正在卸载 %1...

; *** Shutdown block reasons
ShutdownBlockReasonInstallingApp=正在安装 %1。
ShutdownBlockReasonUninstallingApp=正在卸载 %1。

[CustomMessages]
NameAndVersion=%1 %2
AdditionalIcons=快捷方式：
CreateDesktopIcon=创建桌面快捷方式(&D)
CreateQuickLaunchIcon=创建快速启动栏图标(&Q)
ProgramOnTheWeb=访问 %1 主页
UninstallProgram=卸载 %1
LaunchProgram=立即启动 %1
AssocFileExtension=将 %2 文件关联到 %1(&A)
AssocingFileExtension=正在关联 %2 文件...
AutoStartProgramGroupDescription=启动项：
AutoStartProgram=开机自动启动 %1（推荐）
AddonHostProgramNotFound=在所选目录中未找到 %1。%n%n是否仍要继续？
