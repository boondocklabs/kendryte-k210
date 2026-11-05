#!/usr/bin/env python3
"""Regenerate public AES reference ciphertexts with OpenSSL and SHA digests with hashlib."""
from pathlib import Path
import hashlib, subprocess
plain=bytes.fromhex('6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710')
keys=['2b7e151628aed2a6abf7158809cf4f3c','8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b','603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4']
assert [len(bytes.fromhex(k)) for k in keys]==[16,24,32]
iv=bytes(range(16))
lines=['// Public NIST SP 800-38A ECB/CBC vectors; SHA references from Python hashlib.', '''pub const fn hex<const N:usize>(s:&str)->[u8;N]{const fn nib(b:u8)->u8{match b{b'0'..=b'9'=>b-b'0',b'a'..=b'f'=>b-b'a'+10,_=>panic!("hex")}}let b=s.as_bytes();assert!(b.len()==N*2);let mut a=[0;N];let mut i=0;while i<N{a[i]=(nib(b[i*2])<<4)|nib(b[i*2+1]);i+=1;}a}''',f'pub const PLAIN:[u8;64]=hex("{plain.hex()}");',f'pub const IV:[u8;16]=hex("{iv.hex()}");']
for i,k in enumerate(keys):lines.append(f'pub const KEY{i}:[u8;{len(k)//2}]=hex("{k}");')
lines+=['pub const KEYS:[&[u8];3]=[&KEY0,&KEY1,&KEY2];','pub const CIPHERS:[[u8;64];6]=[']
for mode in ['ecb','cbc']:
 for i,k in enumerate(keys):
  cmd=['openssl','enc',f'-aes-{len(k)*4}-{mode}','-K',k,'-nopad']
  if mode=='cbc':cmd+=['-iv',iv.hex()]
  c=subprocess.run(cmd,input=plain,capture_output=True,check=True).stdout
  lines.append(f'hex("{c.hex()}"),')
lines+= ['];','pub const SHA_CASES:&[(usize,[u8;32])]=&[']
for n in [0,1,3,55,56,63,64,65,127,128,129,1024,4032,4087,4088,4095,4096,4097,16384,65536]:
 digest=hashlib.sha256(bytes((i*73+19)&255 for i in range(n))).hexdigest()
 lines.append(f'({n},hex("{digest}")),')
lines+= ['];','pub const LONG_CIPHER_SHA:[[u8;32];6]=[']
pattern=bytes((i*73+19)&255 for i in range(65536))
long_ciphers=[]
for mode in ['ecb','cbc']:
 for k in keys:
  cmd=['openssl','enc',f'-aes-{len(k)*4}-{mode}','-K',k,'-nopad']
  if mode=='cbc':cmd+=['-iv',iv.hex()]
  c=subprocess.run(cmd,input=pattern,capture_output=True,check=True).stdout
  long_ciphers.append(c)
  lines.append(f'hex("{hashlib.sha256(c).hexdigest()}"),')
lines+= ['];','pub const AES_PREFIX_SHA:&[(usize,[[u8;32];6])]=&[']
for n in [1008,1024,1040,16368,16384,16400]:
 lines.append(f'({n},[')
 for c in long_ciphers:lines.append(f'hex("{hashlib.sha256(c[:n]).hexdigest()}"),')
 lines.append(']),')
lines+= ['];',f'pub const SHA_UNALIGNED:[u8;32]=hex("{hashlib.sha256(pattern[1:57]).hexdigest()}");',f'pub const ABC:[u8;32]=hex("{hashlib.sha256(b"abc").hexdigest()}");']
(Path(__file__).resolve().parents[1] / 'examples/support/crypto_vectors.rs').write_text('\n'.join(lines)+'\n')
