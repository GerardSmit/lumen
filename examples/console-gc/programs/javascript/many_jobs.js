// More queued continuations than one batch of the host's job loop.
let finished = 0, sum = 0;
async function worker(n) {
    for (let i = 0; i < 4; i++) sum += await n;
    finished++;
}
const all = [];
for (let n = 0; n < 300; n++) all.push(worker(n));
Promise.all(all).then(() => console.log("finished", finished, sum));
console.log("queued", finished);
