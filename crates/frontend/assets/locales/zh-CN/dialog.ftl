# 对话框、文件夹浏览器、网络对话框

# 按钮
button-connect = 连 接
button-view = 查看
button-reject = 拒绝
button-accept = 同意
button-custom = 自定义
button-bind = 绑定
button-remove = 移除
button-configure = 配置
button-unbind = 解绑
button-withdraw = 撤回
button-request = 请求
button-unauthorize = 解除
button-unblock = 解除屏蔽
button-block = 屏蔽
button-reset = 重置
button-manual-add = 手动添加
button-fix-firewall = 修复防火墙
button-check-update = 检查更新
button-clear = 清除
button-new-zone = 新建分组
button-import = 导入

# 文件夹浏览器
folder-browser-title = 选择文件夹
folder-browser-title-file = 选择文件
folder-browser-title-cue = 选择 CUE 文件
folder-browser-cue-hint = CUE 和对应的单个 FLAC 文件需放在同一目录。
folder-browser-no-cue = 此目录没有 CUE 文件
folder-browser-storage = 存储位置
folder-browser-root-home = 主目录
folder-browser-root-music = 音乐
folder-browser-root-downloads = 下载
folder-browser-root-filesystem = 根目录
folder-browser-root-app-music = 应用音乐
folder-browser-root-internal = 内部存储
folder-browser-select-this = 选择此文件夹
folder-browser-select-this-file = 选择此文件
folder-browser-selected-file = 已选择：{ $file }
folder-browser-parent = 上一级
folder-browser-title-external = 选择目录
folder-browser-title-playlist = 选择歌单
folder-browser-select-external = 添加所选目录
folder-browser-no-subdirectories = 这里没有子文件夹，可以选择当前文件夹。
folder-browser-already-added = 这个文件夹已在音乐库中。
folder-browser-empty = 此目录没有可选文件

# 直连对话框
direct-dialog-title = 手动添加设备
direct-dialog-desc = 输入 IP 地址或域名直连远程涟音设备
direct-dialog-address-label = 地址
direct-dialog-address-placeholder = 192.168.1.5:42001 或 music.example.com:12121
direct-dialog-format-hint = IP:端口、域名:端口或 [IPv6]:端口
direct-dialog-security = 安全提示：首次连接新设备时，请在两端核对 PublicKey 指纹以确认设备身份
direct-dialog-connecting = 正在连接...
direct-dialog-result-new-device = 已连接到新设备
direct-dialog-result-new-device-hint = 设备已添加到「陌生」列表，可在列表中请求访问或绑定
direct-dialog-result-merged = 地址已添加到已知设备
direct-dialog-result-merged-hint = 该设备已存在，直连地址已自动合并到设备地址列表
direct-dialog-result-already-exists = 该设备已在设备列表中
direct-dialog-result-blocked = 该设备已被屏蔽，无法添加地址
direct-dialog-result-error = 连接失败

# 添加设备与二维码
pairing-add-device = 添加设备
pairing-mode-device-id = 设备 ID
pairing-target-label = 设备 ID、IP 或域名
pairing-target-placeholder = 例如 192.168.1.5:12121
pairing-scan-entry-hint = 扫描另一台设备的涟音二维码
pairing-address-help = 地址需带端口，IPv6 使用 [IPv6]:端口。
find-device-action = 查找
find-device-searching = 正在查找设备…
find-device-invalid = 请输入有效的设备 ID、IP 地址或域名。
find-device-local = 这是本机的设备 ID 或地址，请输入另一台设备的信息。
find-device-network-unavailable = 网络服务未运行。请开启网络服务后重试。
find-device-not-found = 未找到设备。请确认设备在线，并检查输入后重试。
find-device-cancelled = 查找已取消。
find-device-error = 无法完成查找，请重试。
pairing-scan = 扫一扫
pairing-scan-invalid = 无法使用此二维码，请重扫
pairing-scan-unavailable = 无法使用相机，仍可手动添加
pairing-scan-permission = 请允许涟音使用相机，或手动添加
pairing-copy-target = 复制
pairing-copied-target = 已复制
pairing-copy-error = 无法复制

# 待处理请求
pending-bind-pair = 绑定配对
pending-waiting-pin = 等待对方输入 PIN
settings-network-pending-waiting-access-response = 等待对方处理
settings-network-access-request-rate-limited = 请求暂时受到限制，请稍后再试
settings-network-access-request-busy = 对方暂时无法处理请求，请稍后再试
settings-network-access-request-conflict = 该请求已失效，请刷新设备状态后重试
settings-network-access-request-forbidden = 对方不允许接收此请求
pending-request-bind = 请求绑定
pending-verify-failed = 验证失败，已无剩余次数
pending-verify-error = 验证服务异常，请重试

# 权限对话框
permission-desc = 选择设备角色和用户关系，系统将自动计算推荐权限。
permission-device-role = 本设备角色
permission-relation = 对方关系
permission-dialog-tab-basics = 基础
permission-dialog-tab-permissions = 权限
permission-dialog-basics-name = 名称
permission-dialog-basics-device-type = 平台
permission-dialog-basics-status = 状态
permission-dialog-basics-endpoint = Endpoint
permission-dialog-basics-direct-addresses = 直连地址
permission-dialog-basics-no-direct-address = 暂无直连地址
permission-dialog-basics-address-manual = 手动
permission-dialog-basics-address-auto = 自动
permission-dialog-basics-add-direct-address = 添加直连地址

# 重命名对话框
rename-dialog-local-title = 修改客户端名称
rename-dialog-local-field = 客户端名称
rename-dialog-local-placeholder = 输入新的客户端名称
rename-dialog-remote-title = 修改备注名
rename-dialog-remote-field = 备注名
rename-dialog-remote-placeholder = 输入对该设备的备注名

# 配对比对
pairing-comparison-waiting-for-code = 正在准备比对代码…
pairing-comparison-instruction = 请核对两台设备上的配对码
pairing-comparison-waiting-for-peer = 本机已确认，等待另一台设备确认。
pairing-comparison-finishing = 正在完成绑定…
pairing-comparison-confirm = 确认一致
pairing-binding = 绑定中
pairing-comparison-continue = 继续配对
pairing-comparison-cancel = 取消配对

# 配对结束提示
pairing-ended-unreachable = 无法连接对方设备，请检查网络后重试
pairing-ended-rejected = 对方拒绝了本次配对
pairing-ended-error = 配对过程出错，请重试
pairing-ended-superseded = 已收到配对请求，请先处理当前配对
pairing-progress-connecting = 正在连接设备…
pairing-progress-sending = 正在发送配对请求…
pairing-progress-bound = 已绑定
pairing-progress-invalid-confirmation = 配对确认与本次请求不符。
pairing-progress-confirmation-unknown = 暂未收到配对确认。
pairing-progress-save-local = 本机未能保存绑定。
pairing-progress-activation-required = 请先激活本机，再发起绑定。
pairing-progress-expired = 本次配对已过期，请重新发起。
pairing-progress-cancelled = 配对已取消。
pairing-progress-read-failed = 操作未完成，请查看配对状态后重试。
settings-network-pairing-request-rate-limited = 配对请求暂时受到限制，请稍后再试

permission-dialog-address-remove-failed = 删除地址失败，请重试

remote-dialog-load-failed = 无法读取最新设备详情，请重试。
