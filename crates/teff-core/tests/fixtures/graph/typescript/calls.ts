// calls: caller -> callee
export function callee() {}

export function caller() {
  callee();
}
