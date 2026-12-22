function go(replace, delta) {
  function scale(x) { return x * delta }
  const frame = new Float64Array(48)
  let f = scale
  for (let i = 0; i < frame.length; i++) {
    if (i === 17 && replace) f = x => 3 - x
    if (i === 29) f = scale
    frame[i] = f(i)
  }
  return Array.from(frame)
}
console.log(JSON.stringify([go(true, 2), go(false, -3), go(true, 0.25)]))
