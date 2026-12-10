export function login(user: string): string {
  return sign(user);
}

function sign(user: string): string {
  return user;
}

export const MAX = 10;
