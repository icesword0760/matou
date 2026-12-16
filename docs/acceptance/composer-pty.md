# 原卡切回会话的失败定位

2026-12-13，macOS 本地断网沙箱，真实 PTY、模拟会话、默认 Hello。原合同仍失败，完成 0/3 次往返。以下结果补充 [退出草稿验收末节](composer-quit-draft.md)。

## AC01 首次切回在哪里失败

在独立源码副本的原合同中，第一次切换到终端后，切回会话进入 `owner_switch.rs` 的 `switch_action → terminal_activity`。数据库状态查询成功。随后 `terminal_has_children` 执行 `Command::new("/bin/ps").args(["-A", "-o", "pid=,stat="]).output()`，该调用直接返回 I/O 错误，`raw_os_error() == Some(libc::EPERM)`。没有取得 Output，未进入退出状态判断，也未进入本次交接的终端释放核验。

修前和修后探针均依次记录 `PTY_ACTIVITY → PTY_STATUS_OK → PTY_PS_CALL → PTY_PS_OUTPUT_IO_EPERM → PTY_ACTIVITY_ERROR`。在当前隔离环境中，产品无法取得终端子进程检查所需的证据。未定位到更底层的系统调用或具体权限规则，不能据此推断其他环境的表现。未发现保留原检查、策略和真实 PTY 的纯夹具修法。

## AC02 当前卡立即失败

合同先筛选当前卡，再把 Error 和 SwitchFailed 分别转成固定的 REQUEST_FAILED 和 SWITCH_FAILED。其他卡、无关模式继续忽略。合成测试修前 1 失败、1 通过，修后 2 通过。原脚本修后退出 101，报告 REQUEST_FAILED。副本从第一次请求切回到返回错误耗时小于 1 秒。原卡三轮往返、重复确认、每轮同一会话且代次变化的断言均保留。

## AC03 回收与复跑

两轮副本均在合同清理时观察到运行时正常退出 0，早于兜底 kill。只确认运行时进程回收，未独立验证全部 PTY 后代退出。未验证成功切回、后续轮次、普通桌面环境或真实账号。

在本集成树根目录执行下列命令。P 是本地忽略目录，独立复跑需保留其中的 run.sh 和 mark.py。每条命令单独运行。后两条当前预期均返回 101，不能计为通过。

```bash
P=.superpowers/sdd/composer-fourcards-1213/pty
bash "$P/run.sh" synthetic
bash "$P/run.sh" switch
bash "$P/run.sh" probe
```

switch 直接运行原 quit-draft/run.sh switch 并过滤输出。synthetic 仅换测试过滤条件。probe 新建独立源码和 target，沿用原脚本，标记仅写入副本。三者使用相同的断网策略、临时 HOME、离线锁定依赖及两路编译。P 下 red.log、synthetic.log、switch.log 分别记录合成修前、修后和原合同结果，probe.log 和 probe-fixed.log 对应修前、修后副本。测试进程失败和运行时正常退出是两个独立结果。
