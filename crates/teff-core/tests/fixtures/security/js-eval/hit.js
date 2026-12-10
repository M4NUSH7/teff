const input = process.argv[2];
const out = eval(input);
const make = new Function(input);
