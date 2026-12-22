function Run(data: Int32Array): bigint {
    let resumeAt: number = ((-1) | 0);
    let errors: number = 0;
    let checksum: bigint = BigInt(0);
    for (let request: number = 0; (request < data.length); (request = ((request + 1) | 0))) {
        if ((request < resumeAt)) {
            (checksum = BigInt.asIntN(64, (checksum - BigInt(((request + 1) | 0)))));
            continue;
        }
        let probe: boolean = (request === resumeAt);
        if ((data[request] < 102)) {
            (errors = ((errors + 1) | 0));
            if ((probe || (errors >= 3))) {
                (resumeAt = ((request + 13) | 0));
                (errors = 0);
            }
        }
        else {
            (errors = 0);
            (resumeAt = ((-1) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((request + 1) | 0)), ((probe ? 3 : 1))) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let probeScenario: Int32Array = new Int32Array(29);
    probeScenario.fill(255);
    (probeScenario[0] = (probeScenario[1] = (probeScenario[2] = (probeScenario[15] = 0))));
    if ((Run(probeScenario) !== BigInt(((-297) | 0)))) {
        throw new Error("Main returned " + 1);
    }
    let data: Int32Array = new Int32Array(1024);
    let state: number = 302699;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 4); (rep = ((rep + 1) | 0))) {
        (data[0] = (data[1] = (data[2] = ((rep < 2) ? 0 : 255))));
        (data[15] = (((((rep & 1) | 0)) === 0) ? 0 : 255));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
