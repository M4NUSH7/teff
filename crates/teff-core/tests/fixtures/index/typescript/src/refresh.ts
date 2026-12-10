import { login } from "./auth";

export function rotate(token: string): string {
  return login(token);
}
