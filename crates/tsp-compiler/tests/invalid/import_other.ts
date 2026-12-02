import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
import fs from "node:fs";
