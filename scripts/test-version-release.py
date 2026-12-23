"""Offline release integration tests; no compilation or real publishing."""
import hashlib
import importlib.util
import json
import os
from itertools import count
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = ['windows-x64', 'macos-arm64', 'linux-x64']


def fake_gh(args):
    state_path = Path(os.environ['FAKE_GH_STATE'])
    state = json.loads(state_path.read_text(encoding='utf-8'))
    state['calls'].append(args)
    if args[:2] == ['release', 'view']:
        assert args[2] == os.environ['TAG']
        assert args[-4:] == ['--json', 'databaseId,isDraft', '--jq', '[.databaseId, .isDraft] | @tsv']
        print('7\t' + str(state['draft']).lower())
    elif args[:2] == ['api', '--paginate']:
        assert args[-2:] == ['--jq', '.[] | [.name, .state, .size, .digest] | @tsv']
        for asset in state['assets']:
            print('\t'.join(str(asset[key]) for key in ['name', 'state', 'size', 'digest']))
    elif args[:2] == ['release', 'upload']:
        assert len(args) == 4, 'Uploads must never use --clobber'
        asset = Path(args[3])
        state['assets'].append(asset_record(asset))
    else:
        raise AssertionError('Unexpected gh invocation')
    state_path.write_text(json.dumps(state), encoding='utf-8')


def asset_record(path):
    data = path.read_bytes()
    return dict(name=path.name, state='uploaded', size=len(data),
                digest='sha256:' + hashlib.sha256(data).hexdigest())


class ReleaseTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.shell = os.environ.get('TEST_SHELL') or shutil.which('sh')
        if not cls.shell and os.name == 'nt' and shutil.which('git'):
            cls.shell = str(Path(shutil.which('git')).parent.parent / 'usr/bin/bash.exe')
        if not cls.shell:
            raise RuntimeError('Install a POSIX shell or set TEST_SHELL')

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='maa-release-tests-')
        self.work = Path(self.temp.name).resolve()
        self.addCleanup(self.cleanup)
        for name in ['.version-settings', 'package.json', 'package-lock.json',
                     'src-tauri/Cargo.toml', 'src-tauri/tauri.conf.json']:
            target = self.work / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)
        for name in ['ci', 'scripts/version-publish']:
            shutil.copytree(ROOT / name, self.work / name)
        self.version = json.loads((self.work / 'package.json').read_text(encoding="utf-8"))['version']
        self.branch = 'Release-' + self.version
        self.changelog = '### 修复\n\n- 版本发布测试\n'
        self.notes_path = 'docs/releases/' + self.version + '.md'
        (self.work / 'docs/releases').mkdir(parents=True)
        self.write(self.notes_path, self.changelog)
        self.bin = self.work / 'test-bin'
        self.bin.mkdir()
        self.scratch = self.work / 'scratch'
        self.scratch.mkdir()
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('RELEASE_', 'GITHUB_', 'GH_', 'VP_', 'XIL_', 'BASH_FUNC_'))
                    and k not in ('BASH_ENV', 'ENV')}
        self.env.update(PATH=str(self.bin) + os.pathsep + str(Path(self.shell).parent) + os.pathsep + os.environ['PATH'],
                        TMPDIR=self.scratch.as_posix(),
                        TEST_PYTHON=Path(sys.executable).as_posix(),
                        TEST_RUNNER=Path(__file__).resolve().as_posix())
        self.write('test-bin/curl', '#!/bin/sh\nprintf blocked > network-attempt\nexit 97\n')
        self.write('test-bin/gh', '#!/bin/sh\nexec "$TEST_PYTHON" "$TEST_RUNNER" --fake-gh "$@"\n')
        (self.bin / 'curl').chmod(0o755)
        (self.bin / 'gh').chmod(0o755)

    def cleanup(self):
        # Only remove the freshly created, resolved system-temp directory.
        assert self.work.parent == Path(tempfile.gettempdir()).resolve()
        assert self.work.name.startswith('maa-release-tests-')
        self.temp.cleanup()

    def write(self, name, content):
        (self.work / name).write_text(content, encoding='utf-8', newline='\n')

    def run_sh(self, script, *args, expected=0, env=None):
        probe = subprocess.run([self.shell, '-c', 'command -v curl'], env=env or self.env,
                               capture_output=True, text=True, cwd=self.work, timeout=10)
        self.assertIn('maa-release-tests-', probe.stdout, 'Network blocker must take precedence')
        result = subprocess.run([self.shell, script, *args], cwd=self.work, env=env or self.env,
                                stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                encoding='utf-8', timeout=30,
                                creationflags=0x08000000 if os.name == 'nt' else 0)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        self.assertFalse((self.work / 'network-attempt').exists(), 'Real publishing must never run')
        self.assertEqual(list(self.scratch.iterdir()), [], 'Temporary files must be cleaned')
        return result

    def run_linux_window_smoke(self, search, *, expected=0, app=None, shorten_timeout=False, cleanup=None):
        stubs = {
            'openbox': 'exit 0\n',
            'xdotool': search,
            'wmctrl': 'case "$1" in\n'
                      '  -m) exit 0 ;;\n'
                      '  -ic) printf "%s\\n" "$@" > window-closed ;;\n'
                      '  *) exit 2 ;;\n'
                      'esac\n',
            'smoke-app': app or 'echo "smoke fixture started" >&2\n'
                                'while [ ! -f window-closed ]; do sleep .05; done\n',
        }
        env = dict(self.env)
        if cleanup:
            (self.work / 'window-closed').unlink(missing_ok=True)
            stubs['rm'] = ('[ "$#" -eq 3 ] || exit 2\n'
                           'case "$3" in "$TMPDIR"/tmp.*) ;; *) exit 2 ;; esac\n' + cleanup)
        if shorten_timeout:
            result = subprocess.run([self.shell, '-c', 'command -v timeout'], cwd=self.work,
                                    env=env, capture_output=True, text=True, timeout=10, check=True)
            env['SMOKE_TEST_TIMEOUT'] = result.stdout.strip()
            stubs['timeout'] = '[ "$1" = 60 ] || exit 2\nshift\nexec "$SMOKE_TEST_TIMEOUT" 2 "$@"\n'
        for name, body in stubs.items():
            self.write(f'test-bin/{name}', '#!/bin/sh\n' + body)
            (self.bin / name).chmod(0o755)
        return self.run_sh('ci/smoke-linux-window.sh', './test-bin/smoke-app', expected=expected, env=env)

    def test_linux_window_smoke_retries_bad_window_and_empty_search(self):
        self.run_linux_window_smoke('''
if [ ! -f bad-window ]; then
    touch bad-window
    echo 'X Error of failed request: BadWindow (invalid Window parameter)' >&2
    exit 1
fi
if [ ! -f no-match ]; then
    touch no-match
    exit 1
fi
printf '4194307\\n4194308\\n'
''')
        self.assertTrue((self.work / 'bad-window').is_file())
        self.assertTrue((self.work / 'no-match').is_file())
        self.assertEqual((self.work / 'window-closed').read_text().splitlines(), ['-ic', '0x400003'])

    def test_linux_window_smoke_reports_persistent_bad_window_at_timeout(self):
        result = self.run_linux_window_smoke('''
echo search >> search-attempts
echo 'X Error of failed request: BadWindow (invalid Window parameter)' >&2
exit 1
''', expected=1, shorten_timeout=True)
        self.assertGreater(len((self.work / 'search-attempts').read_text().splitlines()), 1)
        self.assertIn('Timed out waiting for a visible main window', result.stderr)
        self.assertFalse((self.work / 'window-closed').exists())

    def test_linux_window_smoke_reports_unexpected_search_error_immediately(self):
        result = self.run_linux_window_smoke('''
echo search >> search-attempts
echo 'Error: Cannot open display' >&2
exit 1
''', expected=1)
        self.assertEqual((self.work / 'search-attempts').read_text().splitlines(), ['search'])
        self.assertIn('Cannot open display', result.stderr)
        self.assertFalse((self.work / 'window-closed').exists())

    def test_linux_window_smoke_fails_if_application_exits_before_opening(self):
        result = self.run_linux_window_smoke('exit 1\n', expected=1, shorten_timeout=True,
                                             app='echo "smoke fixture exited" >&2\nexit 7\n')
        self.assertIn('Application exited before a visible main window appeared', result.stderr)
        self.assertIn('smoke fixture exited', result.stderr)

    def test_linux_window_smoke_disables_shader_cache_and_retries_a_busy_cleanup(self):
        self.run_linux_window_smoke(
            'printf "4194307\\n"\n',
            app='test "$MESA_SHADER_CACHE_DISABLE" = true || exit 7\n'
                'while [ ! -f window-closed ]; do sleep .05; done\n',
            cleanup='''
echo cleanup >> cleanup-attempts
if [ ! -f busy ]; then
    touch busy
    echo "rm: cannot remove '$3/cache/mesa_shader_cache': Directory not empty" >&2
    exit 1
fi
exec /usr/bin/rm "$@"
''')
        self.assertEqual((self.work / 'cleanup-attempts').read_text().splitlines(), ['cleanup'] * 2)

    def test_linux_window_smoke_does_not_hide_cleanup_or_application_errors(self):
        for message, attempts in [('Directory not empty', 5), ('Permission denied', 1)]:
            with self.subTest(message=message):
                (self.work / 'cleanup-attempts').write_text('')
                result = self.run_linux_window_smoke(
                    'printf "4194307\\n"\n', expected=1,
                    cleanup=f'echo cleanup >> cleanup-attempts\n/usr/bin/rm "$@"\necho "{message}" >&2\nexit 1\n')
                self.assertIn(message, result.stderr)
                self.assertEqual(len((self.work / 'cleanup-attempts').read_text().splitlines()), attempts)
        result = self.run_linux_window_smoke(
            'printf "4194307\\n"\n', expected=7,
            app='while [ ! -f window-closed ]; do sleep .05; done\nexit 7\n',
            cleanup='if [ ! -f busy ]; then touch busy; echo "Directory not empty" >&2; exit 1; fi\n'
                    'exec /usr/bin/rm "$@"\n')
        self.assertNotIn('Directory not empty', result.stderr)

    def tray_fixture(self):
        # Load the real test on hosts without GTK, a session bus or an X server.
        spec = importlib.util.spec_from_file_location('tray_smoke', self.work / 'ci/test-linux-tray.py')
        tray = importlib.util.module_from_spec(spec)
        bus, xlib = Mock(), Mock()
        bus.service.Object = object
        xlib.X.IsViewable = 2
        xlib.error.BadWindow = type('BadWindow', (Exception,), {})
        with patch.dict(sys.modules, {'dbus': bus, 'dbus.service': bus.service,
                                      'dbus.mainloop.glib': Mock(), 'gi.repository': Mock(), 'Xlib': xlib}):
            spec.loader.exec_module(tray)
        tray.time = Mock()
        tray.time.monotonic.side_effect = count()
        tray.subprocess = Mock()
        tray.subprocess.Popen.return_value.poll.return_value = None
        tray.windows = Mock(return_value=[])
        tray.geometry = Mock(return_value=(0, 0, 16, 16))
        conn = tray.display.Display.return_value
        conn.get_default_screen.return_value = 0
        owner = Mock(id=80)
        owner.get_attributes.return_value.map_state = 2
        owner.get_wm_class.return_value = ('stalonetray', 'Stalonetray')
        owner.query_tree.return_value.children = []
        conn.get_selection_owner.return_value = owner
        icon = Mock(id=90)
        icon.get_wm_class.return_value = ('my-ai-assistant', 'My-ai-assistant')
        icon.get_attributes.return_value.map_state = 2
        return tray, conn, owner, icon

    def test_linux_tray_waits_for_a_live_owner_and_rediscovers_nested_icons(self):
        tray, conn, owner, icon = self.tray_fixture()
        conn.get_selection_owner.return_value = 0
        self.assertIsNone(tray.tray_window(conn, 7))
        conn.get_selection_owner.return_value = owner
        owner.get_attributes.return_value.map_state = 0
        self.assertIsNone(tray.tray_window(conn, 7))
        owner.get_attributes.return_value.map_state = 2
        self.assertEqual(tray.tray_window(conn, 7), '0x50')
        socket = Mock()
        socket.get_wm_class.return_value = None
        socket.query_tree.return_value.children = [icon]
        owner.query_tree.side_effect = [tray.error.BadWindow(), Mock(children=[socket]), Mock(children=[socket])]
        self.assertIsNone(tray.tray_window(conn, 7, icon=True))
        icon.get_attributes.return_value.map_state = 0
        icon.query_tree.return_value.children = []
        self.assertIsNone(tray.tray_window(conn, 7, icon=True))
        icon.get_attributes.return_value.map_state = 2
        self.assertEqual(tray.tray_window(conn, 7, icon=True), '0x5a')

    def test_linux_tray_retries_only_initial_docking_and_keeps_hidpi_checks(self):
        tray, conn, owner, icon = self.tray_fixture()
        host1, app1, host2, app2 = [Mock() for _ in range(4)]
        for proc in (host1, app1, host2, app2):
            proc.poll.return_value = None
        tray.subprocess.Popen.side_effect = [host1, app1, host2, app2]
        owner.query_tree.side_effect = lambda: Mock(children=[icon] if host1.wait.called else [])
        tray.windows.side_effect = [[], [('panel', 480)], []]
        with patch('sys.stderr'):
            tray.test_xembed('/test-app', hidpi=True)
        conn.intern_atom.assert_called_once_with('_NET_SYSTEM_TRAY_S0')
        self.assertEqual(tray.subprocess.Popen.call_count, 4)
        for call in tray.subprocess.Popen.call_args_list[1::2]:
            self.assertEqual(call.kwargs['env']['GDK_SCALE'], '2')
        self.assertEqual(tray.subprocess.run.call_count, 2)
        for proc in (host1, app1, host2, app2):
            proc.wait.assert_called_once()
        conn.close.assert_called_once()

    def test_linux_tray_interaction_failure_does_not_retry_startup(self):
        tray, conn, owner, icon = self.tray_fixture()
        # A plug replaced during the first paint must not receive the click.
        old_icon = Mock(id=89)
        old_icon.get_wm_class.return_value = icon.get_wm_class.return_value
        old_icon.get_attributes.return_value.map_state = 2
        owner.query_tree.side_effect = [Mock(children=[old_icon]), Mock(children=[icon])]
        with self.assertRaisesRegex(tray.WaitTimeout, 'single left-click did not open'):
            tray.test_xembed('/test-app')
        self.assertEqual(tray.subprocess.Popen.call_count, 2)
        self.assertEqual(tray.subprocess.Popen.call_args.kwargs['env']['GDK_SCALE'], '1')
        tray.geometry.assert_called_once_with('0x5a')
        conn.close.assert_called_once()

    def test_linux_tray_persistent_docking_timeout_and_early_exit_still_fail(self):
        tray, conn, _, _ = self.tray_fixture()
        with patch('sys.stderr'), self.assertRaisesRegex(tray.WaitTimeout, 'not docked'):
            tray.test_xembed('/test-app')
        self.assertEqual(tray.subprocess.Popen.call_count, 4)
        conn.close.assert_called_once()
        tray, conn, _, _ = self.tray_fixture()
        tray.subprocess.Popen.return_value.poll.return_value = 3
        with self.assertRaisesRegex(RuntimeError, 'stalonetray exited with status 3'):
            tray.test_xembed('/test-app')
        self.assertEqual(tray.subprocess.Popen.call_count, 1)
        conn.close.assert_called_once()
        tray, conn, _, _ = self.tray_fixture()
        host, app = Mock(), Mock()
        host.poll.return_value = None
        app.poll.return_value = 7
        tray.subprocess.Popen.side_effect = [host, app]
        with self.assertRaisesRegex(RuntimeError, 'application exited with status 7'):
            tray.test_xembed('/test-app')
        self.assertEqual(tray.subprocess.Popen.call_count, 2)
        conn.close.assert_called_once()

    def gate(self, branch=None, expected=0, env=None):
        return self.run_sh('scripts/version-publish/check-version.sh', '--branch',
                           branch or self.branch, expected=expected, env=env)

    def test_current_version_and_three_platforms(self):
        self.assertEqual(self.run_sh('ci/read-version.sh').stdout.strip(), self.version)
        self.assertIn('platforms=3', self.gate().stdout)
        self.assertFalse((self.work / 'release-out').exists())

    def test_branch_case_canonical_form_and_version(self):
        for branch in ['release-' + self.version, 'Release-01.3.0', 'Release-100.0.0',
                       'Release-1.3.0-beta', 'Release-0.0.0', 'master']:
            with self.subTest(branch=branch):
                self.gate(branch, expected=2)

    def test_every_manual_version_companion_is_checked(self):
        for name, pointer in [('package.json', ['version']), ('package-lock.json', ['version']),
                              ('package-lock.json', ['packages', '', 'version'])]:
            with self.subTest(name=name, pointer=pointer):
                original = (self.work / name).read_text(encoding="utf-8")
                data = json.loads(original)
                target = data
                for key in pointer[:-1]:
                    target = target[key]
                target[pointer[-1]] = '0.0.0'
                self.write(name, json.dumps(data))
                self.gate(expected=2)
                self.write(name, original)
        name = 'src-tauri/Cargo.toml'
        self.write(name, (self.work / name).read_text(encoding="utf-8").replace(
            'version = "' + self.version + '"', 'version = "0.0.0"', 1))
        self.gate(expected=2)

    def test_missing_settings_requires_confirmation(self):
        (self.work / '.version-settings').unlink()
        self.assertIn('E_SETTINGS_MISSING_CONFIRMATION_REQUIRED', self.gate(expected=3).stderr)

    def test_settings_are_data_and_reject_secrets_duplicates_and_unknown_platforms(self):
        original = (self.work / '.version-settings').read_text(encoding="utf-8")
        cases = [original + 'GITHUB_REGISTRY_TOKEN=fake\n', original + 'RELEASE_BACKEND=github\n',
                 original.replace('linux-x64', 'linux-arm64'),
                 original.replace('GITHUB_REGISTRY_BRANCH=main', 'GITHUB_REGISTRY_BRANCH=$(touch injected)')]
        for text in cases:
            self.write('.version-settings', text)
            self.gate(expected=2)
            self.assertFalse((self.work / 'injected').exists())

    def test_ambient_configuration_cannot_override_settings(self):
        env = dict(self.env, RELEASE_PROJECT_CODE='wrong', GITHUB_RELEASE_TAG='wrong',
                   GITHUB_RELEASE_ASSET_NAME='wrong', GITHUB_REGISTRY_BRANCH='bad..branch')
        self.assertIn('project=my-ai-assistant', self.gate(env=env).stdout)

    def prepare(self):
        self.write('notes.txt', self.changelog)
        self.run_sh('ci/register-release.sh', 'prepare', self.branch, 'notes.txt')

    def test_prepare_all_platforms_offline(self):
        self.prepare()
        for platform in PLATFORMS:
            raw = (self.work / 'release-out' / platform / 'release.json').read_text(encoding="utf-8")
            self.assertIn('版本发布测试', raw)
            self.assertNotIn(r'\u7248\u672c', raw)
            body = json.loads(raw)
            manifest = f'https://github.com/bgluminous/my-ai-assistant/releases/download/v{self.version}/updater-{platform}.json'
            self.assertEqual(body, dict(version=self.version, changelog=self.changelog, forceUpdate=False,
                                       extra={'updater': {'manifestUrl': manifest}}))

    def workflow_step(self, name, filename='release.yml'):
        workflow = (ROOT / '.github/workflows' / filename).read_text(encoding='utf-8')
        step = workflow.split('      - name: ' + name + '\n', 1)[1].split('\n      - ', 1)[0]
        command = step.split('        run: ', 1)[1]
        if command.startswith('|\n'):
            return '\n'.join(line[10:] for line in command[2:].splitlines() if line.strip()) + '\n'
        return command.splitlines()[0] + '\n'

    def run_retry(self, *, job=None, other='success', latest=None, annotations=None):
        # Reproduce a hosted runner allocation failure without invoking the real GitHub CLI.
        build = dict(name='Build macos-arm64', id=42, conclusion='cancelled', runner_id=0,
                     steps=[], check_run_url='https://api.github.com/repos/example/project/check-runs/73')
        build.update(job or {})
        jobs = [dict(name='Check version and create draft release', conclusion='success'),
                build, dict(name='Build windows-x64', conclusion=other),
                dict(name='Build linux-x64', conclusion='success'),
                dict(name='Publish release', conclusion='skipped')]
        current = dict(path='.github/workflows/release.yml', run_attempt=1, status='completed', conclusion='failure')
        current.update(latest or {})
        if annotations is None:
            annotations = [dict(annotation_level='failure', message=(
                'The job was not acquired by Runner of type hosted even after multiple attempts'))]
        responses = {
            'actions/runs/17/attempts/1/jobs?per_page=100': dict(total_count=len(jobs), jobs=jobs),
            'check-runs/73/annotations': annotations,
            'actions/runs/17': current,
        }
        posts = []

        def gh(args, **kwargs):
            self.assertEqual(args[:3], ['gh', 'api', '--method'])
            method, url = args[3:]
            self.assertTrue(url.startswith('repos/example/project/'))
            path = url.removeprefix('repos/example/project/')
            if method == 'POST':
                posts.append(path)
                return subprocess.CompletedProcess(args, 0)
            self.assertEqual(method, 'GET')
            return subprocess.CompletedProcess(args, 0, stdout=json.dumps(responses[path]).encode())

        self.write('retry.py', self.workflow_step('Retry unassigned build', 'retry-release.yml'))
        with patch.dict(os.environ, GITHUB_REPOSITORY='example/project', RELEASE_RUN_ID='17'), \
                patch('subprocess.run', side_effect=gh), patch('builtins.print'):
            runpy.run_path(str(self.work / 'retry.py'))
        return posts

    def test_unassigned_runner_retries_only_the_affected_build_once(self):
        self.assertEqual(self.run_retry(), ['actions/jobs/42/rerun'])

    def test_retry_skips_cancellation_real_failures_and_other_jobs(self):
        for case in [
            dict(annotations=[]),
            dict(annotations=[dict(annotation_level='notice', message='Due to capacity constraints')]),
            dict(annotations=[dict(annotation_level='failure', message='The operation was canceled.')]),
            dict(job=dict(runner_id=123)),
            dict(job=dict(runner_name='GitHub Actions 123')),
            dict(job=dict(conclusion='failure', steps=[dict(name='Build macOS release')])),
            dict(job=dict(name='Publish release')),
            dict(other='failure'),
            dict(other='cancelled'),
        ]:
            with self.subTest(case=case):
                self.assertEqual(self.run_retry(**case), [])

    def test_retry_skips_stale_attempts_and_other_workflows(self):
        for latest in [dict(run_attempt=2), dict(status='in_progress'), dict(conclusion='cancelled'),
                       dict(path='.github/workflows/other.yml')]:
            with self.subTest(latest=latest):
                self.assertEqual(self.run_retry(latest=latest), [])

    def write_workflow_notes(self, previous='v1.4.0'):
        # The reviewed file is the only source of product changes, even on first release.
        self.changelog = ('### 新增\n\n- 支持下载记录筛选\n- 显示同步详情\n\n'
                          '### 修复\n\n- 修复同步异常\n\n')
        self.write(self.notes_path, self.changelog)
        self.write('test-bin/git', '''#!/bin/sh
case "$1" in
  describe) [ -n "$TEST_PREVIOUS_TAG" ] || exit 1; printf '%s\\n' "$TEST_PREVIOUS_TAG" ;;
  *) printf unexpected > unexpected-git-read; exit 97 ;;
esac
''')
        (self.bin / 'git').chmod(0o755)
        env = dict(self.env, TEST_PREVIOUS_TAG=previous, APP_NAME='my-ai-assistant',
                   GH_REPO='example/project', TAG='v' + self.version, VERSION=self.version, REF_NAME=self.branch)
        self.write('write-notes.sh', self.workflow_step('Write release notes'))
        self.run_sh('write-notes.sh', env=env)
        self.write('prepare-notes.sh', self.workflow_step('Prepare registry input without network access'))
        self.run_sh('prepare-notes.sh', env=env)
        self.assertFalse((self.work / 'unexpected-git-read').exists(), 'CI must not compose commit text')
        return (self.work / 'changelog.md').read_text(encoding='utf-8')

    def test_workflow_registers_changes_without_download_or_installation_instructions(self):
        changelog = self.write_workflow_notes()
        self.assertEqual(changelog, self.changelog)
        notes = (self.work / 'notes.md').read_text(encoding='utf-8')
        for text in ['## 下载', '## 变更', '_x64-setup.exe', '_amd64.AppImage', '_amd64.deb',
                     '-1.x86_64.rpm', 'SmartScreen', 'xattr -cr', '完整对比：']:
            self.assertIn(text, notes)
            self.assertNotIn(text, changelog)
        self.assertEqual(notes.count(changelog), 1)
        for platform in PLATFORMS:
            record = json.loads((self.work / 'release-out' / platform / 'release.json').read_text(encoding='utf-8'))
            self.assertEqual(record['changelog'], changelog)

    def test_first_release_also_registers_only_its_changes(self):
        changelog = self.write_workflow_notes(previous='')
        self.assertEqual(changelog, self.changelog)
        self.assertNotIn('完整对比：', (self.work / 'notes.md').read_text(encoding='utf-8'))
        for platform in PLATFORMS:
            record = json.loads((self.work / 'release-out' / platform / 'release.json').read_text(encoding='utf-8'))
            self.assertEqual(record['changelog'], changelog)

    def test_missing_empty_and_placeholder_notes_block_release(self):
        (self.work / self.notes_path).unlink()
        self.assertIn('E_CHANGELOG', self.gate(expected=2).stderr)
        for notes in ['', '  \n', '### 新增\n', '- TODO\n', '- 待补充\n', '- 正常条目\r\n',
                      '- ' + '字' * 16001 + '\n']:
            with self.subTest(notes=notes[:30]):
                self.write(self.notes_path, notes)
                self.gate(expected=2)

    def test_wrong_version_notes_and_mismatched_preparation_are_rejected(self):
        (self.work / self.notes_path).rename(self.work / 'docs/releases/0.0.0.md')
        self.assertIn('E_CHANGELOG', self.gate(expected=2).stderr)
        self.write(self.notes_path, self.changelog)
        self.write('notes.txt', '- 自动拼接的另一份说明\n')
        result = self.run_sh('ci/register-release.sh', 'prepare', self.branch, 'notes.txt', expected=2)
        self.assertIn('E_CHANGELOG_MISMATCH', result.stderr)
        self.assertFalse((self.work / 'release-out').exists())

    def test_canonical_json_outputs_utf8_and_required_escapes(self):
        value = {'中文键': '更新"路径\\测试\n😀', 'control': '\x01'}
        self.write('unicode.json', json.dumps(value) + '\n')
        raw = self.run_sh('scripts/version-publish/json-tool.sh', 'canonical', 'unicode.json').stdout
        self.assertIn('中文键', raw)
        self.assertIn('更新', raw)
        self.assertIn('😀', raw)
        self.assertNotIn(r'\u4e2d', raw)
        self.assertNotIn(r'\ud83d', raw)
        self.assertIn(r'\"', raw)
        self.assertIn(r'\\', raw)
        self.assertIn(r'\n', raw)
        self.assertIn(r'\u0001', raw)
        self.assertEqual(json.loads(raw), value)

    def test_publish_rejects_missing_or_wrong_saved_input(self):
        self.run_sh('ci/register-release.sh', 'publish', self.branch, 'windows-x64', expected=2)
        self.prepare()
        self.write('release-out/windows-x64/release.json', '{"version":"0.0.0"}\n')
        result = self.run_sh('ci/register-release.sh', 'publish', self.branch, 'windows-x64', expected=2)
        self.assertIn('E_PREPARED_VERSION_MISMATCH', result.stderr)

    def test_registry_plan_saves_pretty_utf8_json(self):
        body = {'version': self.version, 'downloadUrl': 'https://example.com/app',
                'changelog': '更新 😀\n"说明"\\路径',
                'extra': {'中文键': [False, 0, None, {}, [], {'large': 9007199254740993}], 'control': '\x01'}}
        self.write('input.json', json.dumps(body) + '\n')
        self.write('old.json', 'null\n')
        self.write('latest.json', 'null\n')
        self.write('index.json', '[]\n')
        (self.work / 'plan').mkdir()
        self.write('plan.sh', 'LC_ALL=C; export LC_ALL\n'
                   'exec awk -f scripts/version-publish/json.awk -f scripts/version-publish/release.awk\n')
        env = dict(self.env, VP_OP='plan', VP_FILE='input.json', VP_FILE2='old.json',
                   VP_LATEST='latest.json', VP_INDEX='index.json', VP_DIR='plan',
                   RELEASE_PROJECT_CODE='my-ai-assistant', RELEASE_PLATFORM_CODE='windows-x64')
        self.run_sh('plan.sh', env=env)
        for name in ('record.json', 'latest.json', 'index.json'):
            raw = (self.work / 'plan' / name).read_bytes().decode('utf-8')
            self.assertEqual(raw, json.dumps(json.loads(raw), ensure_ascii=False, indent=2) + '\n')
        record = json.loads((self.work / 'plan/record.json').read_text(encoding='utf-8'))
        for key, value in body.items():
            self.assertEqual(record[key], value)

    def test_registration_uses_saved_input_and_platform_specific_existing_asset(self):
        self.prepare()
        self.write('notes.txt', 'Changed after preparation\n')
        self.write('scripts/version-publish/publish-version.sh', '''#!/bin/sh
if [ "$1" = validate ]; then exit 0; fi
printf '%s\\n' "$GITHUB_RELEASE_TAG" "$GITHUB_RELEASE_ASSET_NAME" "$RELEASE_PLATFORM_CODE" "$@" > invocation
''')
        for platform, suffix in [('windows-x64', '_x64-setup.exe'), ('macos-arm64', '_aarch64.dmg'),
                                 ('linux-x64', '_amd64.AppImage')]:
            self.run_sh('ci/register-release.sh', 'publish', self.branch, platform)
            invocation = (self.work / 'invocation').read_text(encoding="utf-8").splitlines()
            self.assertEqual(invocation[:3], ['v' + self.version, 'my-ai-assistant_' + self.version + suffix, platform])
            self.assertNotIn('--asset', invocation)
            body = json.loads((self.work / 'release-out' / platform / 'release.json').read_text(encoding="utf-8"))
            self.assertEqual(body['changelog'], self.changelog)

    def upload_fixture(self, draft=True, existing=True):
        asset = self.work / 'app.exe'
        asset.write_bytes(b'original installer')
        state = dict(draft=draft, assets=[asset_record(asset)] if existing else [], calls=[])
        self.write('gh-state.json', json.dumps(state))
        self.env.update(GH_REPO='example/project', TAG='v' + self.version,
                        FAKE_GH_STATE=(self.work / 'gh-state.json').as_posix())
        return state

    def test_upload_missing_asset_and_verify_digest(self):
        self.upload_fixture(existing=False)
        self.run_sh('ci/upload-release-assets.sh', 'app.exe')
        state = json.loads((self.work / 'gh-state.json').read_text(encoding="utf-8"))
        self.assertEqual(sum(call[:2] == ['release', 'upload'] for call in state['calls']), 1)

    def test_matching_draft_asset_is_reused(self):
        self.upload_fixture()
        self.run_sh('ci/upload-release-assets.sh', 'app.exe')
        state = json.loads((self.work / 'gh-state.json').read_text(encoding="utf-8"))
        self.assertEqual(state['calls'][0][:2], ['release', 'view'])
        self.assertTrue(all(call[0] == 'api' for call in state['calls'][1:]))

    def test_conflicting_asset_is_never_replaced(self):
        state = self.upload_fixture()
        state['assets'][0]['digest'] = 'sha256:' + '0' * 64
        self.write('gh-state.json', json.dumps(state))
        result = self.run_sh('ci/upload-release-assets.sh', 'app.exe', expected=2)
        self.assertIn('E_ASSET_DIGEST_CONFLICT', result.stderr)
        state = json.loads((self.work / 'gh-state.json').read_text(encoding="utf-8"))
        self.assertEqual(state['calls'][0][:2], ['release', 'view'])
        self.assertTrue(all(call[0] == 'api' for call in state['calls'][1:]))

    def test_published_release_is_never_modified(self):
        self.upload_fixture(draft=False)
        self.run_sh('ci/upload-release-assets.sh', 'app.exe', expected=2)
        state = json.loads((self.work / 'gh-state.json').read_text(encoding="utf-8"))
        self.assertEqual(len(state['calls']), 1)


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == '--fake-gh':
        fake_gh(sys.argv[2:])
    else:
        unittest.main(verbosity=2)
