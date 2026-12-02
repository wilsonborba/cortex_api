"""Installer regression tests. All services, builds and system paths are doubles."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import unittest


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.repo = self.base / 'repo'
        self.repo.mkdir()
        source = Path(__file__).resolve().parents[2]
        self.script = 'install.sh' if (source / 'scripts/install.sh').exists() else 'install-service.sh'
        self.names = ['cortex-api'] if self.script == 'install.sh' else ['hippocampus-api', 'hippocampus']
        (self.repo / 'scripts').mkdir()
        shutil.copy2(source / 'scripts' / self.script, self.repo / 'scripts' / self.script)
        for helper in ['stage_prism.py', 'activate_prism.py']:
            shutil.copy2(source / 'scripts' / helper, self.repo / 'scripts' / helper)
        shutil.copytree(source / 'deploy' / 'prism', self.repo / 'deploy' / 'prism')
        (self.repo / 'src').mkdir()
        (self.repo / 'src/main.rs').write_text('fn main() {}\n')
        (self.repo / 'Cargo.toml').write_text('[package]\nname="synthetic"\n')
        (self.repo / 'Cargo.lock').write_text('# synthetic\n')
        subprocess.run(['git', 'init', '-q', str(self.repo)], check=True)
        subprocess.run(['git', '-C', str(self.repo), 'add', '.'], check=True)
        self.build = self.base / 'external-target'
        (self.build / 'release').mkdir(parents=True)
        for name in self.names:
            p = self.build / 'release' / name
            p.write_bytes(Path('/bin/sleep').read_bytes() + name.encode())
            p.chmod(0o755)
        self.bin = self.base / 'bin'
        self.bin.mkdir()
        self.env = dict(os.environ, PATH=str(self.bin) + ':' + os.environ['PATH'],
                        TEST_REPO=str(self.repo), TEST_BUILD=str(self.build), TEST_ADMIN='1',
                        CORTEX_CGROUP_ROOT=str(self.base / 'cgroup'))
        self.helper('cargo', '''import json,os,sys
from pathlib import Path
args=sys.argv[1:]
if args and args[0]=='build': (Path(os.environ['TEST_REPO'])/'cargo.log').write_text(json.dumps(args))
if args[0]=='metadata': print(json.dumps({'target_directory':os.environ['TEST_BUILD']}))
elif os.environ.get('TEST_BUILD_FAIL')=='1': sys.exit(1)
elif os.environ.get('TEST_CHANGE_SOURCE')=='1': (Path(os.environ['TEST_REPO'])/'src/main.rs').write_text('changed during build')
''')
        self.helper('id', '''import os,sys
if sys.argv[1:]==['-u'] and os.environ.get('TEST_ADMIN')=='1': print('0')
else: os.execv('/usr/bin/id',['id']+sys.argv[1:])
''')
        self.helper('install', '''import os,sys
from pathlib import Path
args=sys.argv[1:]
with (Path(os.environ['TEST_REPO'])/'order.log').open('a') as f:f.write('install:'+args[-1]+'\\n')
if args[-1].startswith('/etc/systemd/system/'):
 p=Path(os.environ['TEST_REPO'])/'units'/Path(args[-1]).name;p.parent.mkdir(exist_ok=True);args[-1]=str(p)
os.execv('/usr/bin/install',['install']+args)
''')
        self.helper('python3', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=sys.argv[1:]
if len(args)>=3 and args[0].endswith('stage_prism.py') and args[1]=='stage':
 p=Path(args[2]);p.mkdir(parents=True,exist_ok=True)
 with (root/'order.log').open('a') as f:f.write('stage-prism\\n')
elif len(args)>=3 and args[0].endswith('stage_prism.py') and args[1]=='check':
 with (root/'order.log').open('a') as f:f.write('check-prism\\n')
elif args and args[0].endswith('activate_prism.py'):
 event='preflight-prism' if len(args)>1 and args[1]=='--preflight' else 'activate-prism'
 with (root/'order.log').open('a') as f:f.write(event+'\\n')
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        self.helper('systemctl', '''import json,os,signal,subprocess,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=[a for a in sys.argv[1:] if a!='--no-ask-password'];state=root/'pids.json'
pids=json.loads(state.read_text()) if state.exists() else {}
with (root/'service.log').open('a') as f:f.write(' '.join(args)+'\\n')
with (root/'order.log').open('a') as f:f.write('systemctl:'+' '.join(args)+'\\n')
if args[0]=='restart':
 for unit in args[1:]:
  name='hippocampus' if unit=='hippocampus-scheduler.service' else unit.removesuffix('.service')
  p=subprocess.Popen([str(root/'target/release'/name),'60'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
  pids[unit]=p.pid
 state.write_text(json.dumps(pids))
elif args[0]=='stop':
 for unit in args[1:]:
  pid=pids.pop(unit,0)
  if pid:
   try: os.kill(pid,signal.SIGTERM)
   except ProcessLookupError: pass
 state.write_text(json.dumps(pids))
elif args[0]=='show':
 pid=pids.get(args[1],0)
 if any('LoadState' in a for a in args):
  active='active' if args[1] in pids else 'inactive'
  sub='running' if args[1] in pids else 'dead'
  print(f'LoadState=loaded\\nActiveState={active}\\nSubState={sub}\\nMainPID={pid}\\nControlGroup=')
 else:
  print(pid)
elif args[0]=='is-active':sys.exit(0 if args[-1] in pids else 1)
''')
        self.addCleanup(self.stop_doubles)

    def helper(self, name, body):
        p = self.bin / name
        p.write_text('#!/usr/bin/python3\n' + body)
        p.chmod(0o755)

    def stop_doubles(self):
        path = self.repo / 'pids.json'
        if path.exists():
            for pid in json.loads(path.read_text()).values():
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass

    def run_script(self, mode, success=True):
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), mode],
                           env=self.env, capture_output=True, text=True, timeout=15)
        if success:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        else:
            self.assertNotEqual(r.returncode, 0)
            self.assertFalse((self.repo / 'service.log').exists(), 'Changed a service before validation')
        return r

    def test_external_target_is_staged_and_checked(self):
        self.run_script('--prepare')
        self.run_script('--check')
        self.assertFalse((self.repo / 'target').exists())
        self.assertNotIn('SupplementaryGroups=prism', (self.repo / 'var/deploy/cortex-api.service').read_text())
        for name in self.names:
            self.assertEqual((self.repo / 'var/deploy' / name).read_bytes(),
                             (self.build / 'release' / name).read_bytes())

    def test_prepare_respects_cargo_build_jobs_environment(self):
        self.env['CARGO_BUILD_JOBS'] = '1'
        self.run_script('--prepare')
        args = json.loads((self.repo / 'cargo.log').read_text())
        jobs_index = args.index('-j')
        self.assertEqual(args[jobs_index + 1], '1')

    def test_enabled_prism_requires_explicit_asset_directories_before_build(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        result = self.run_script('--prepare', success=False)
        self.assertIn('CORTEX_PRISM_RUNTIME_SOURCE', result.stderr)
        self.assertFalse((self.repo / 'service.log').exists())
        self.assertFalse((self.repo / 'var/deploy').exists())

    def test_explicit_false_overrides_dotenv_prism_enablement(self):
        (self.repo / '.env').write_text('CORTEX_BONSAI_ENABLED=true\n')
        self.env['CORTEX_BONSAI_ENABLED'] = 'false'
        self.run_script('--prepare')
        self.assertFalse((self.repo / 'var/deploy/prism').exists())
        self.assertNotIn('SupplementaryGroups=prism', (self.repo / 'var/deploy/cortex-api.service').read_text())

    def test_explicit_empty_overrides_dotenv_prism_enablement(self):
        (self.repo / '.env').write_text('CORTEX_BONSAI_ENABLED=true\n')
        self.env['CORTEX_BONSAI_ENABLED'] = ''
        self.run_script('--prepare')
        self.assertFalse((self.repo / 'var/deploy/prism').exists())
        self.assertNotIn('SupplementaryGroups=prism', (self.repo / 'var/deploy/cortex-api.service').read_text())

    def test_service_runtime_enablement_matches_prepared_prism_choice(self):
        cases = [
            ('true', 'false', True),
            ('false', 'true', False),
            ('', 'true', False),
            (None, 'true', True),
            (None, 'false', False),
        ]
        for caller_value, dotenv_value, expected in cases:
            with self.subTest(caller=caller_value, dotenv=dotenv_value):
                shutil.rmtree(self.repo / 'var', ignore_errors=True)
                (self.repo / '.env').write_text(f'CORTEX_BONSAI_ENABLED={dotenv_value}\n')
                self.env.pop('CORTEX_BONSAI_ENABLED', None)
                if caller_value is not None:
                    self.env['CORTEX_BONSAI_ENABLED'] = caller_value
                if expected:
                    for key, path in [('CORTEX_PRISM_RUNTIME_SOURCE', 'runtime-input'),
                                      ('CORTEX_BONSAI_MODEL_SOURCE', 'model-input')]:
                        source = self.base / path
                        source.mkdir(exist_ok=True)
                        self.env[key] = str(source)
                self.run_script('--prepare')
                unit = (self.repo / 'var/deploy/cortex-api.service').read_text()
                self.assertEqual('SupplementaryGroups=prism' in unit, expected)
                self.assertEqual((self.repo / 'var/deploy/prism').is_dir(), expected)
                exec_line = next(line.removeprefix('ExecStart=') for line in unit.splitlines()
                                 if line.startswith('ExecStart='))
                argv = exec_line.split()
                self.assertEqual(argv[:2], ['/usr/bin/env', f'CORTEX_BONSAI_ENABLED={str(expected).lower()}'])
                # Model systemd's EnvironmentFile first, then run the rendered ExecStart.
                runtime = dict(os.environ, CORTEX_BONSAI_ENABLED=dotenv_value)
                command = argv[:2] + ['/usr/bin/python3', '-c',
                                      'import os; print(os.environ["CORTEX_BONSAI_ENABLED"])']
                result = subprocess.run(command, env=runtime, capture_output=True, text=True, check=True)
                self.assertEqual(result.stdout.strip(), str(expected).lower())

    def test_prism_group_is_rendered_and_assets_install_before_cortex_restart(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        unit = self.repo / 'var/deploy/cortex-api.service'
        self.assertIn('SupplementaryGroups=prism', unit.read_text())
        self.assertTrue((self.repo / 'var/deploy/prism').is_dir())

        self.run_script('--activate')
        events = (self.repo / 'order.log').read_text().splitlines()
        prism_install = events.index('activate-prism')
        prism_preflight = events.index('preflight-prism')
        cortex_unit_install = events.index('install:/etc/systemd/system/cortex-api.service')
        cortex_restart = events.index('systemctl:restart cortex-api.service')
        self.assertLess(prism_preflight, prism_install)
        self.assertLess(prism_install, cortex_unit_install)
        self.assertLess(cortex_unit_install, cortex_restart)

    def test_activation_replaces_old_binaries_and_checks_running_artifacts(self):
        (self.repo / 'target/release').mkdir(parents=True)
        for name in self.names:
            (self.repo / 'target/release' / name).write_text('old executable')
        self.run_script('--prepare')
        result = self.run_script('--activate')
        self.assertIn('run the prepared release binaries', result.stdout)
        for name in self.names:
            self.assertEqual((self.repo / 'target/release' / name).read_bytes(),
                             (self.build / 'release' / name).read_bytes())
        self.assertEqual(len(list((self.repo / 'units').glob('*.service'))), len(self.names))

    def test_corrupted_binary_is_rejected_before_service_changes(self):
        self.run_script('--prepare')
        (self.repo / 'var/deploy' / self.names[0]).write_text('corrupt')
        self.run_script('--activate', success=False)

    def test_changed_source_is_rejected_before_service_changes(self):
        self.run_script('--prepare')
        (self.repo / 'src/main.rs').write_text('changed source')
        self.run_script('--activate', success=False)

    def test_missing_stage_is_rejected_before_service_changes(self):
        self.run_script('--activate', success=False)

    def test_failed_build_preserves_previous_stage(self):
        self.run_script('--prepare')
        before = (self.repo / 'var/deploy/artifacts.sha256').read_bytes()
        self.env['TEST_BUILD_FAIL'] = '1'
        self.run_script('--prepare', success=False)
        self.assertEqual(before, (self.repo / 'var/deploy/artifacts.sha256').read_bytes())

    def test_source_change_during_build_is_rejected(self):
        self.env['TEST_CHANGE_SOURCE'] = '1'
        self.run_script('--prepare', success=False)
        self.assertFalse((self.repo / 'var/deploy').exists())

    def test_checks_work_across_system_languages(self):
        for name in ['a_b.rs', 'ab.rs']:
            (self.repo / 'src' / name).write_text('// synthetic')
        subprocess.run(['git', '-C', str(self.repo), 'add', 'src'], check=True)
        self.env['LC_ALL'] = 'C.UTF-8'
        self.run_script('--prepare')
        self.env['LC_ALL'] = 'en_SG.UTF-8'
        self.run_script('--check')

    def test_changed_embedded_migration_is_rejected(self):
        (self.repo / 'migrations').mkdir()
        migration = self.repo / 'migrations/001.sql'
        migration.write_text('SELECT 1;')
        subprocess.run(['git', '-C', str(self.repo), 'add', 'migrations'], check=True)
        self.run_script('--prepare')
        migration.write_text('SELECT 2;')
        self.run_script('--activate', success=False)

    def test_changed_prism_deployment_input_is_rejected(self):
        self.run_script('--prepare')
        unit = self.repo / 'deploy/prism/prism.service'
        unit.write_text(unit.read_text() + '\n# changed after prepare\n')
        self.run_script('--activate', success=False)

    def test_activation_requires_administrator(self):
        self.run_script('--prepare')
        self.env['TEST_ADMIN'] = '0'
        if os.getuid() == 0:
            self.helper('id', "import sys\nif sys.argv[1:]==['-u']: print('1000')\nelse: print('users')\n")
        r = self.run_script('--activate', success=False)
        self.assertIn('Administrator rights', r.stderr)

    def test_units_from_another_checkout_are_rejected(self):
        self.run_script('--prepare')
        stage = self.repo / 'var/deploy'
        unit = next(stage.glob('*.service'))
        unit.write_text(unit.read_text().replace('WorkingDirectory=' + str(self.repo), 'WorkingDirectory=/synthetic/other'))
        files = [stage / n for n in self.names] + list(stage.glob('*.service'))
        (stage / 'artifacts.sha256').write_text(''.join(
            hashlib.sha256(p.read_bytes()).hexdigest() + '  ' + p.name + '\n' for p in files))
        self.run_script('--activate', success=False)

    def test_failed_activation_restores_previous_binary(self):
        (self.repo / 'target/release').mkdir(parents=True)
        binary = self.repo / 'target/release' / self.names[0]
        binary.write_text('previous executable')
        self.run_script('--prepare')
        self.helper('systemctl', '''import sys
args=[a for a in sys.argv[1:] if a!='--no-ask-password']
if args and args[0]=='is-enabled': sys.exit(1)
if args and args[0]=='is-active': sys.exit(1)
if args and args[0]=='restart': sys.exit(1)
if args and args[0]=='show':
 if any('LoadState' in a for a in args):
  print('LoadState=loaded\\nActiveState=inactive\\nSubState=dead\\nMainPID=0\\nControlGroup=')
 else:
  print('0')
''')
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                           env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(binary.read_text(), 'previous executable')

    def test_failed_verification_stops_service_rolls_back_prism_and_removes_new_binary(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=sys.argv[1:]
if len(args)>=3 and args[0].endswith('stage_prism.py') and args[1]=='stage':
 p=Path(args[2]);p.mkdir(parents=True,exist_ok=True)
elif len(args)>=3 and args[0].endswith('stage_prism.py') and args[1]=='check':
 pass
elif args and args[0].endswith('activate_prism.py'):
 with (root/'prism-calls.log').open('a') as f:f.write(' '.join(args[1:])+'\\n')
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        self.helper('systemctl', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=[a for a in sys.argv[1:] if a!='--no-ask-password']
with (root/'svc-rollback.log').open('a') as f:f.write(' '.join(args)+'\\n')
if args[0]=='is-enabled': sys.exit(1)
if args[0]=='is-active': sys.exit(1)
if args[0]=='show':
 if any('LoadState' in a for a in args):
  print('LoadState=loaded\\nActiveState=inactive\\nSubState=dead\\nMainPID=0\\nControlGroup=')
 else:
  print('0')
''')
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                           env=self.env, capture_output=True, text=True, timeout=20)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse((self.repo / 'target/release' / self.names[0]).exists())
        prism_calls = (self.repo / 'prism-calls.log').read_text().splitlines()
        self.assertTrue(any('--hold-rollback ' in line for line in prism_calls))
        self.assertTrue(any(line.startswith('--rollback ') for line in prism_calls))
        svc_calls = (self.repo / 'svc-rollback.log').read_text().splitlines()
        self.assertIn('stop cortex-api.service', svc_calls)

    def test_check_binds_prism_identity_to_verified_cortex_unit(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=sys.argv[1:]
if len(args)>=3 and args[0].endswith('stage_prism.py') and args[1]=='check':
 with (root/'check-user.log').open('w') as f:f.write(' '.join(args[2:])+'\\n')
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        self.run_script('--check')
        logged = (self.repo / 'check-user.log').read_text()
        self.assertIn('--cortex-user ', logged)

    def test_preflight_failure_after_stopping_active_cortex_rolls_back(self):
        (self.repo / 'target/release').mkdir(parents=True)
        prior_bin = self.repo / 'target/release' / self.names[0]
        prior_bin.write_bytes(Path('/bin/sleep').read_bytes() + b'prior')
        prior_bin.chmod(0o755)
        unit_dir = self.repo / 'var/existing-unit'
        unit_dir.mkdir(parents=True)
        (unit_dir / 'cortex-api.service').write_text('[Unit]\nDescription=Prior\n')
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
args=sys.argv[1:]
if args and args[0].endswith('activate_prism.py') and '--preflight' in args:
 sys.exit(1)
elif len(args)>=3 and args[0].endswith('stage_prism.py'):
 pass
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        self.helper('systemctl', '''import json,os,signal,subprocess,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=[a for a in sys.argv[1:] if a!='--no-ask-password'];state=root/'pids.json'
pids=json.loads(state.read_text()) if state.exists() else {}
with (root/'preflight-svc.log').open('a') as f:f.write(' '.join(args)+'\\n')
if args[0]=='is-enabled': print('enabled'); sys.exit(0)
if args[0]=='is-active': sys.exit(0 if args[-1] in pids else 1)
if args[0]=='show':
 pid=pids.get(args[1],0)
 if any('LoadState' in a for a in args):
  active='active' if args[1] in pids else 'inactive'
  sub='running' if args[1] in pids else 'dead'
  print(f'LoadState=loaded\\nActiveState={active}\\nSubState={sub}\\nMainPID={pid}\\nControlGroup=')
 else:
  print(pid)
if args[0]=='stop':
 pid=pids.pop(args[1],0)
 if pid:
  try: os.kill(pid,signal.SIGTERM)
  except ProcessLookupError: pass
 state.write_text(json.dumps(pids))
elif args[0]=='start':
 p=subprocess.Popen([str(root/'target/release/cortex-api'),'60'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
 pids[args[1]]=p.pid
 state.write_text(json.dumps(pids))
''')
        # Pretend prior cortex-api.service is running on disk via pids.json.
        (self.repo / 'pids.json').write_text(json.dumps({'cortex-api.service': 0}))
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                           env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r.returncode, 0)
        svc = (self.repo / 'preflight-svc.log').read_text().splitlines()
        self.assertIn('stop cortex-api.service', svc)
        self.assertEqual(prior_bin.read_bytes(), Path('/bin/sleep').read_bytes() + b'prior')

    def test_commit_failure_preserves_rollback_directory(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=sys.argv[1:]
if args and args[0].endswith('activate_prism.py'):
 if '--commit' in args:
  (root/'commit-called.log').write_text(' '.join(args[1:])+'\\n')
  sys.exit(1)
elif len(args)>=3 and args[0].endswith('stage_prism.py'):
 pass
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                           env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue((self.repo / 'commit-called.log').exists())
        self.assertTrue(list((self.repo / 'var').glob('rollback.*')))

    def test_placement_only_and_release_gpu_gate_cli(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
from pathlib import Path
root=Path(os.environ['TEST_REPO']);args=sys.argv[1:]
if args and args[0].endswith('activate_prism.py'):
 with (root/'gate.log').open('a') as f:f.write(' '.join(args[1:])+'\\n')
elif len(args)>=3 and args[0].endswith('stage_prism.py'):
 pass
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        r1 = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate', '--placement-only'],
                            env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(r1.returncode, 0, r1.stdout + r1.stderr)
        r2 = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--release-gpu-gate'],
                            env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
        gate_log = (self.repo / 'gate.log').read_text().splitlines()
        self.assertTrue(any('--placement-only' in line for line in gate_log))
        self.assertIn('--release-gpu-hold', gate_log)

    def test_activator_partial_failure_preserving_hold_dir_keeps_rollback_dir(self):
        self.env['CORTEX_BONSAI_ENABLED'] = 'true'
        self.env['CORTEX_PRISM_RUNTIME_SOURCE'] = str(self.base / 'runtime-input')
        self.env['CORTEX_BONSAI_MODEL_SOURCE'] = str(self.base / 'model-input')
        (self.base / 'runtime-input').mkdir()
        (self.base / 'model-input').mkdir()
        self.run_script('--prepare')
        self.helper('python3', '''import os,sys
from pathlib import Path
args=sys.argv[1:]
if args and args[0].endswith('activate_prism.py') and '--hold-rollback' in args:
 hold=Path(args[args.index('--hold-rollback')+1])
 hold.mkdir(parents=True,exist_ok=True)
 (hold/'state.json').write_text('{"retained":true}')
 sys.exit(1)
elif len(args)>=3 and args[0].endswith('stage_prism.py'):
 pass
else: os.execv('/usr/bin/python3',['python3']+args)
''')
        r = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                           env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r.returncode, 0)
        retained = list((self.repo / 'var').glob('rollback.*/prism/state.json'))
        self.assertTrue(retained)

    def test_rollback_refuses_overwrite_when_quiescence_unknown_or_cgroup_populated(self):
        (self.repo / 'target/release').mkdir(parents=True)
        (self.repo / 'target/release' / self.names[0]).write_text('prior binary')
        self.run_script('--prepare')
        self.helper('systemctl', '''import sys
args=[a for a in sys.argv[1:] if a!='--no-ask-password']
if args[0]=='is-enabled': sys.exit(1)
if args[0]=='is-active': sys.exit(1)
if args[0]=='restart': sys.exit(1)
if args[0]=='show': sys.exit(1)
''')
        r1 = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                            env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r1.returncode, 0)
        self.assertEqual((self.repo / 'target/release' / self.names[0]).read_bytes(),
                         (self.build / 'release' / self.names[0]).read_bytes())
        self.assertTrue(list((self.repo / 'var').glob('rollback.*')))

        shutil.rmtree(next((self.repo / 'var').glob('rollback.*')), ignore_errors=True)
        cg = self.base / 'cgroup/system.slice/cortex-api.service'
        (cg / 'child').mkdir(parents=True)
        (cg / 'cgroup.events').write_text('populated 1\n')
        (cg / 'cgroup.procs').write_text('')
        (cg / 'child/cgroup.procs').write_text('888\n')
        self.helper('systemctl', '''import sys
args=[a for a in sys.argv[1:] if a!='--no-ask-password']
if args[0]=='is-enabled': sys.exit(1)
if args[0]=='is-active': sys.exit(1)
if args[0]=='restart': sys.exit(1)
if args[0]=='show':
 if any('LoadState' in a for a in args):
  print('LoadState=loaded\\nActiveState=inactive\\nSubState=dead\\nMainPID=0\\nControlGroup=/system.slice/cortex-api.service')
 else:
  print('0')
''')
        r2 = subprocess.run(['bash', str(self.repo / 'scripts' / self.script), '--activate'],
                            env=self.env, capture_output=True, text=True, timeout=15)
        self.assertNotEqual(r2.returncode, 0)
        self.assertIn('refusing file restoration', r2.stderr)
        self.assertTrue(list((self.repo / 'var').glob('rollback.*')))


if __name__ == '__main__':
    unittest.main()
