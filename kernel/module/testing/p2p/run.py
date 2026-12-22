#!/usr/bin/env python3
"""Run production P2P/Noise core with host OpenSSL crypto, outside the kernel."""
import argparse,json,os,platform,shutil,subprocess,tempfile
from pathlib import Path

def main():
 ap=argparse.ArgumentParser(description=__doc__)
 ap.add_argument('--cargo',default=None);ap.add_argument('--cc',default='cc')
 ap.add_argument('--release',action='store_true')
 ap.add_argument('--test-filter',default=None)
 a=ap.parse_args();here=Path(__file__).resolve().parent;module=here.parents[1]
 target={'x86_64':'x86_64-unknown-linux-gnu','aarch64':'aarch64-unknown-linux-gnu'}.get(platform.machine())
 if target is None:raise SystemExit('Unsupported host architecture')
 with tempfile.TemporaryDirectory(prefix='stcp-p2p-host-') as tmp:
  t=Path(tmp);obj=t/'host_crypto.o'
  subprocess.run([a.cc,'-std=c11','-O2','-Wall','-Wextra','-Werror','-c',str(here/'host_crypto.c'),'-o',str(obj)],check=True)
  import shutil
  shutil.copytree(Path(__file__).resolve().parents[2] / "rust/vendor", t / "vendor")
  (t/'Cargo.toml').write_text('[package]\nname="stcp-kernel-core"\nversion="0.1.0"\nedition="2024"\n[workspace]\n[lib]\npath="harness.rs"\n[dependencies]\ned25519-compact={path="vendor/ed25519-compact",version="=2.4.2",default-features=false,features=["self-verify"]}\n')
  shutil.copy2(module/'rust/Cargo.lock',t/'Cargo.lock')
  root='#![feature(allocator_ext)]\nextern crate alloc;\n'+''.join(f'#[path={json.dumps(str(module/"rust/src"/(m+".rs")))}] mod {m};\n' for m in ['error','kdf','p2p'])
  (t/'harness.rs').write_text(root+(here/'zeroization_allocator.rs').read_text()+(here/'tests.rs').read_text())
  env=os.environ.copy();env['RUSTFLAGS']=f'-A dead_code -C link-arg={obj} -C link-arg=-lcrypto'
  cargo=[a.cargo] if a.cargo else ['rustup','run',os.environ.get('STCP_SCREENING_RUST_TOOLCHAIN','nightly'),'cargo']
  command=cargo+['test','--locked','--manifest-path',str(t/'Cargo.toml'),'--target',target,'--lib']
  if a.release:command.append('--release')
  if a.test_filter:command.extend([a.test_filter,'--','--nocapture'])
  subprocess.run(command,check=True,env=env,cwd=t)
if __name__=='__main__':main()
