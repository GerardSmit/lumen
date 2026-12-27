console.log(['e\u0301'.normalize() === '\u00e9', '\u00e9'.normalize('NFD').length,
  '\ufb01'.normalize('NFKC'), '\u00b2'.normalize('NFKD')].join('|'));
