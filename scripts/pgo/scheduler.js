// Cooperative tasks passing packets through queues: polymorphic methods and linked lists.
class Packet {
  constructor(link, id, kind) { this.link = link; this.id = id; this.kind = kind; this.datum = 0; this.data = [0, 0, 0, 0]; }
}
const append = (packet, queue) => {
  packet.link = null;
  if (queue === null) return packet;
  let next = queue;
  while (next.link !== null) next = next.link;
  next.link = packet;
  return queue;
};
class Task {
  constructor(scheduler, id, priority, queue) { this.scheduler = scheduler; this.id = id; this.priority = priority; this.queue = queue; this.held = false; this.runs = 0; }
  take() { const p = this.queue; if (p !== null) this.queue = p.link; return p; }
  run() { return this; }
}
class Idle extends Task {
  constructor(s, id, p, count) { super(s, id, p, null); this.seed = 1; this.count = count; }
  run() {
    this.count--;
    if (this.count === 0) return this.scheduler.hold(this);
    if ((this.seed & 1) === 0) { this.seed >>= 1; return this.scheduler.release(4); }
    this.seed = (this.seed >> 1) ^ 0xd008;
    return this.scheduler.release(5);
  }
}
class Worker extends Task {
  constructor(s, id, p, q) { super(s, id, p, q); this.to = 2; this.letter = 0; }
  run() {
    const packet = this.take();
    if (packet === null) return this.scheduler.wait(this);
    this.to = this.to === 2 ? 3 : 2;
    packet.id = this.to;
    packet.datum = 0;
    for (let i = 0; i < 4; i++) {
      this.letter = this.letter >= 26 ? 1 : this.letter + 1;
      packet.data[i] = this.letter;
    }
    return this.scheduler.send(packet);
  }
}
class Handler extends Task {
  constructor(s, id, p, q) { super(s, id, p, q); this.work = null; this.devices = null; }
  run() {
    const packet = this.take();
    if (packet !== null) {
      if (packet.kind === 1) this.work = append(packet, this.work); else this.devices = append(packet, this.devices);
    }
    if (this.work !== null) {
      const count = this.work.datum;
      if (count < 4) {
        if (this.devices !== null) {
          const v = this.devices;
          this.devices = v.link;
          v.datum = this.work.data[count];
          this.work.datum = count + 1;
          return this.scheduler.send(v);
        }
      } else {
        const v = this.work;
        this.work = v.link;
        return this.scheduler.send(v);
      }
    }
    return this.scheduler.wait(this);
  }
}
class Device extends Task {
  constructor(s, id, p) { super(s, id, p, null); this.pending = null; }
  run() {
    const packet = this.take();
    if (packet === null) {
      if (this.pending === null) return this.scheduler.wait(this);
      const v = this.pending;
      this.pending = null;
      return this.scheduler.send(v);
    }
    this.pending = packet;
    return this.scheduler.hold(this);
  }
}
class Scheduler {
  constructor() { this.tasks = []; this.sent = 0; this.holds = 0; }
  add(task) { this.tasks[task.id] = task; }
  release(id) { this.tasks[id].held = false; return this.tasks[id]; }
  hold(task) { this.holds++; task.held = true; return null; }
  wait() { return null; }
  send(packet) {
    const t = this.tasks[packet.id];
    this.sent++;
    packet.link = null;
    t.queue = append(packet, t.queue);
    return t;
  }
  run(rounds) {
    for (let k = 0; k < rounds; k++) {
      let busy = false;
      for (const task of this.tasks) {
        let t = task;
        for (let n = 0; t !== null && t !== undefined && !t.held && n < 8; n++) { t.runs++; t = t.run(); busy = true; }
      }
      if (!busy) break;
      if (k % 7 === 0) for (const t of this.tasks) t.held = t.id === 0 && t.count <= 0;
    }
    return this.sent * 31 + this.holds;
  }
}
let total = 0;
for (let round = 0; round < 30; round++) {
  const s = new Scheduler();
  s.add(new Idle(s, 0, 0, 2000));
  let q = new Packet(null, 1, 1);
  q = new Packet(q, 1, 1);
  s.add(new Worker(s, 1, 1000, q));
  for (const id of [2, 3]) {
    let d = null;
    for (let i = 0; i < 3; i++) d = new Packet(d, id + 2, 0);
    s.add(new Handler(s, id, 2000, d));
  }
  s.add(new Device(s, 4, 4000));
  s.add(new Device(s, 5, 5000));
  total += s.run(3000);
}
console.log('scheduler', total);
