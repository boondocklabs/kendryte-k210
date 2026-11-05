// Public NIST SP 800-38A ECB/CBC vectors; SHA references from Python hashlib.
pub const fn hex<const N: usize>(s: &str) -> [u8; N] {
    const fn nib(b: u8) -> u8 {
        match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => panic!("hex"),
        }
    }
    let b = s.as_bytes();
    assert!(b.len() == N * 2);
    let mut a = [0; N];
    let mut i = 0;
    while i < N {
        a[i] = (nib(b[i * 2]) << 4) | nib(b[i * 2 + 1]);
        i += 1;
    }
    a
}
pub const PLAIN: [u8; 64] = hex(
    "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
);
pub const IV: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f");
pub const KEY0: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c");
pub const KEY1: [u8; 24] = hex("8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b");
pub const KEY2: [u8; 32] = hex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4");
pub const KEYS: [&[u8]; 3] = [&KEY0, &KEY1, &KEY2];
pub const CIPHERS: [[u8; 64]; 6] = [
    hex(
        "3ad77bb40d7a3660a89ecaf32466ef97f5d3d58503b9699de785895a96fdbaaf43b1cd7f598ece23881b00e3ed0306887b0c785e27e8ad3f8223207104725dd4",
    ),
    hex(
        "bd334f1d6e45f25ff712a214571fa5cc974104846d0ad3ad7734ecb3ecee4eefef7afd2270e2e60adce0ba2face6444e9a4b41ba738d6c72fb16691603c18e0e",
    ),
    hex(
        "f3eed1bdb5d2a03c064b5a7e3db181f8591ccb10d410ed26dc5ba74a31362870b6ed21b99ca6f4f9f153e7b1beafed1d23304b7a39f9f3ff067d8d8f9e24ecc7",
    ),
    hex(
        "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b273bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a7",
    ),
    hex(
        "4f021db243bc633d7178183a9fa071e8b4d9ada9ad7dedf4e5e738763f69145a571b242012fb7ae07fa9baac3df102e008b0e27988598881d920a9e64f5615cd",
    ),
    hex(
        "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d39f23369a9d9bacfa530e26304231461b2eb05e2c39be9fcda6c19078c6a9d1b",
    ),
];
pub const SHA_CASES: &[(usize, [u8; 32])] = &[
    (
        0,
        hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
    ),
    (
        1,
        hex("ab897fbdedfa502b2d839b6a56100887dccdc507555c282e59589e06300a62e2"),
    ),
    (
        3,
        hex("2b8c60738b844cd8716c5134363930fbc133c1f41cc0e568dfd0b4106a7b65e1"),
    ),
    (
        55,
        hex("0c43a30970ee9525a6603d5656803c325bded148fa65bbd363df54cb3ac3dee5"),
    ),
    (
        56,
        hex("f4dcdc09c846d1b3621701516b300055c1e7875e216ba019dd4423f5a420f2d0"),
    ),
    (
        63,
        hex("ba3bb62c4369fe74e7b94392d0f04ed284a7b5d7295bfa48fabdb25c01d85ab7"),
    ),
    (
        64,
        hex("cb6862268ca7c02e7b6af558f0e3d236ce9ec7ff41cc746b2848c04c582da94e"),
    ),
    (
        65,
        hex("b68af55df9ce8ee60870e45d10e36b2e8363c9896f6e62478dcb6f593a4d7133"),
    ),
    (
        127,
        hex("a8365b6e6ed1daf56c41bae89ab089c03b671240ae103070480a7f271bdbad57"),
    ),
    (
        128,
        hex("d399f065c9f21e2fd51e2aeadb7768eab7e6e45e5150f31227c9711934a4d1d3"),
    ),
    (
        129,
        hex("d672408e0571636ea21092304eb31ba8fc1fbffc5d5ea6531d62b072714599db"),
    ),
    (
        1024,
        hex("e051d1007607de494c073da3c29903d6c0abfee7a4c0609f560a340a1947b470"),
    ),
    (
        4032,
        hex("0436ad8fb38a8aa64e98065f009a69976a0d1465006f7af26ac6fd0e5d025b23"),
    ),
    (
        4087,
        hex("dff38917ac2f8d8c2c1f7195b31e08118c343461a8aae81f161e94eae6f00b36"),
    ),
    (
        4088,
        hex("6c6dada6ca97ef17b62c11a1436e1ea99f2e0620a672b519ca690f1c7df1bdb7"),
    ),
    (
        4095,
        hex("66f39c4765119a21f5af5de45c21baa547434fbe4c4b355cad80ce76f7e7d3cb"),
    ),
    (
        4096,
        hex("f965b526538d757ca2d6114af6517c57cbcb3650b71d8cfb92046a04ef2f566b"),
    ),
    (
        4097,
        hex("6dea11fd585c26a1d50de04c9fc6c9b3f6918df71bcd53eda777069cd5512243"),
    ),
    (
        16384,
        hex("7d703dafa555ad940cce58b9854f468b1217b4ff3410808e355b273dd891b48e"),
    ),
    (
        65536,
        hex("0bca3b5b2577c1341e7c61a10d9b664333ab04ed8976c8b594a75353dc2fb0ef"),
    ),
];
pub const LONG_CIPHER_SHA: [[u8; 32]; 6] = [
    hex("473699900749d997b9964593431cf93e16874de5bb38aaf61242ca5c775f9fd2"),
    hex("86cd2394841cc24e81660d0cbb033ce43c2443dc8c268f42e1c8c8715bc4ba54"),
    hex("068b37ee4e0e6c4d1c05149353fabcd53a83cae2cdfd6f625122c0877853b7f9"),
    hex("242aa920eea43a3155ba89bde7a79d985477fd64725956b57e56e9f8fbc93fe8"),
    hex("b67fd839166b779854eff203e893032903f30b3635be5fff60987db81496c5b5"),
    hex("aa5d1db76c3a1dad0519f8984ab54996965acdf390ed5a4b609b3fbc43a22fb8"),
];
pub const AES_PREFIX_SHA: &[(usize, [[u8; 32]; 6])] = &[
    (
        1008,
        [
            hex("95709c53cbb9863dfe250f1323894dc816cf2c3be1c57674e43af1d7d2d9187c"),
            hex("563fb0543c0c415e7ef40a7b177925c4696a1c11f03f6ae43b6cbb8e996750b2"),
            hex("6475ae970d0c4b334bceed907adc7aa2bf316b220412f96be485041236000752"),
            hex("fc71b3d654a5683d398f772541563bf245441448fa47bb69000fbd6d3b0f9699"),
            hex("7516f48e7f009c0138178d2ddf3004f4223a419322a431292fd0dc470ff61657"),
            hex("97fd0d873aa855e7a08aa5d894cdce404c3fff3ae95c83457f3c65e67be771a4"),
        ],
    ),
    (
        1024,
        [
            hex("55d6b415d12af12792708364689a7cb225ea6e76576b75a1d15f230b4d1c78fa"),
            hex("312b21ab2c71aa4cd0c4ae63c3f55dd4a368288072e73d9a470697928c1510d9"),
            hex("5d09e2178ec4f49f666f57441a7ed5af2bd17fa2d580c33eb2024f4e3688cb3b"),
            hex("e135f2e3fc2b8760d1c6a7189b1d9f81d7186a6a9f2182762aa1f1292c2bd3a1"),
            hex("3f2a71f493e9dc673a027f2183df962316a117a195499658656f3bee13222d44"),
            hex("1218ce1c62c01f5e84b7081ccea2c90c0931a2d2e3104041151fa1852b4fb3ba"),
        ],
    ),
    (
        1040,
        [
            hex("208ece02bcf8e8a523c533e0924ffb9424e263c052ac835d6cf8a408b3e78c09"),
            hex("0fba3a6cba0b8904f74908c53eac1510db402fc38a2d06980f28ec64c0d942d2"),
            hex("9ce77d0affe0f130dcdbfdc500cc5b3e5cbce2d34c0dedd5482745695a535c53"),
            hex("8cbfd7bbc10974dd5b8e243109939a8e326eb7682afc0c845e300ad3ec0808a7"),
            hex("cedf9a463439c4b1576a3fddd02638adb9067ac9dede4699d8b1598b5bb03013"),
            hex("cd5b1cee6f446224d441343b9b9ce5fd0e21b3ca6d0eacc43bda2f929f33bab2"),
        ],
    ),
    (
        16368,
        [
            hex("422274caa1f0ba9dd926bfe68c447b993cd37de7a124331b3e067497047eb76f"),
            hex("b08e518ddceb3b76de31c60d1190fe6f92836f97e3b9d23c41379e95b7f983e9"),
            hex("9e087f9280d9583869b26de2bc6d95c301e783457fde7005bedd3e0e3deeb1e1"),
            hex("14cdda79b2b317805dd7ce0e52a28014c610c5ba7f16bdac99810cb73a7f298b"),
            hex("564526ced6c199f8e74d3254d5a81050c61e658a213461eb92b8a254dfb92915"),
            hex("e41b541da6294f66d29e4a71eb59c81ec19ec9e766b6a145735c2014ebd2316a"),
        ],
    ),
    (
        16384,
        [
            hex("b40b7ccdc1082254713f231dd3d6dd30ff865ca4edfaf91b60369620423c5cea"),
            hex("e2b57a3a74f52e18837208150a6da3690837db861ba6c75b6d8f4c4591267d92"),
            hex("860995717375ffc869923e5f969d1f1e265870731445ce4cee327b501c5042ab"),
            hex("992bea95b825da744f93ef637d384a5c51f0aa3e8a2ec69caac3330d9aeea354"),
            hex("87d65a28ae8d3c25587f53fc83a43144bd74483f458a51469080fd6942cb0b8c"),
            hex("76ca619af288cfc614997e055b85bbac333f4998a60b12e36c660a6dfd567f92"),
        ],
    ),
    (
        16400,
        [
            hex("cebcc2170f2953fbbec0c6f1eb80aff9b3af997b0c80a3b88efd3652e47b2043"),
            hex("64a9c29d7059e1a03f130153f50dfa2c1c26a7c3172d2fa0b9d032da0c99435a"),
            hex("77b265a3e94a17e09bc6f1065bcec2a1d0f37706278e9aeb751f966ff38ad7f3"),
            hex("99325a586bc7d26adb4aa6f97056efaa1e36f6773c99ef49f0e9700215cdc61c"),
            hex("96260f5bfa2014f9b97839b9b8492359a05a93f6a86b2b4c43d572fa4ea89218"),
            hex("64823c217d2946a5ef97f01836ad861c07fc65f377f4d06f89205741b4ea09c9"),
        ],
    ),
];
pub const SHA_UNALIGNED: [u8; 32] =
    hex("5cf71bca968a8d6cc18d6b1cafb31bb20c197cd682d4fff86a350db327712928");
pub const ABC: [u8; 32] = hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
