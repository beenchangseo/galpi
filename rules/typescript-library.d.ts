// Types of the JavaScript standard library, as far as they say what a value read through them is.
// Written from the ECMAScript specification and TypeScript's documentation of its utility types. A class or interface named here stands for the global of that name in every file.
// Members that only give strings, numbers or booleans are listed so that a name found here is not looked for elsewhere.

type Partial<T> = { [P in keyof T]?: T[P] };
type Required<T> = { [P in keyof T]-?: T[P] };
type Readonly<T> = { readonly [P in keyof T]: T[P] };
type Pick<T, K extends keyof T> = { [P in K]: T[P] };
type Record<K extends keyof any, T> = { [P in K]: T };
type Exclude<T, U> = T extends U ? never : T;
type Extract<T, U> = T extends U ? T : never;
type Omit<T, K extends keyof any> = Pick<T, Exclude<keyof T, K>>;
type NonNullable<T> = T & {};
type Parameters<T> = T extends (...args: infer P) => any ? P : never;
type ConstructorParameters<T> = T extends abstract new (...args: infer P) => any ? P : never;
type ReturnType<T> = T extends (...args: any) => infer R ? R : any;
type InstanceType<T> = T extends abstract new (...args: any) => infer R ? R : any;
type Awaited<T> = T extends PromiseLike<infer U> ? Awaited<U> : T;
type ThisType<T> = {};
type NoInfer<T> = T;
type PropertyKey = string | number | symbol;

interface Object {
  constructor: Function;
  toString(): string;
  toLocaleString(): string;
  valueOf(): Object;
  hasOwnProperty(v: PropertyKey): boolean;
  isPrototypeOf(v: Object): boolean;
  propertyIsEnumerable(v: PropertyKey): boolean;
}
interface ObjectConstructor {
  new (value?: any): Object;
  (value?: any): any;
  prototype: Object;
  assign<T extends {}, U>(target: T, source: U): T & U;
  assign<T extends {}, U, V>(target: T, source1: U, source2: V): T & U & V;
  assign<T extends {}, U, V, W>(target: T, source1: U, source2: V, source3: W): T & U & V & W;
  assign(target: object, ...sources: any[]): any;
  keys(o: {}): string[];
  values<T>(o: { [s: string]: T } | ArrayLike<T>): T[];
  entries<T>(o: { [s: string]: T } | ArrayLike<T>): [string, T][];
  fromEntries<T = any>(entries: Iterable<readonly [PropertyKey, T]>): { [k: string]: T };
  freeze<T>(o: T): Readonly<T>;
  seal<T>(o: T): T;
  preventExtensions<T>(o: T): T;
  create(o: object | null, properties?: any): any;
  defineProperty<T>(o: T, p: PropertyKey, attributes: any): T;
  defineProperties<T>(o: T, properties: any): T;
  getPrototypeOf(o: any): any;
  setPrototypeOf(o: any, proto: object | null): any;
  getOwnPropertyDescriptor(o: any, p: PropertyKey): PropertyDescriptor | undefined;
  getOwnPropertyDescriptors<T>(o: T): any;
  getOwnPropertyNames(o: any): string[];
  getOwnPropertySymbols(o: any): symbol[];
  is(value1: any, value2: any): boolean;
  isFrozen(o: any): boolean;
  isSealed(o: any): boolean;
  isExtensible(o: any): boolean;
  hasOwn(o: object, v: PropertyKey): boolean;
  groupBy<K extends PropertyKey, T>(items: Iterable<T>, keySelector: (item: T, index: number) => K): Partial<Record<K, T[]>>;
}
declare const Object: ObjectConstructor;
interface PropertyDescriptor { configurable?: boolean; enumerable?: boolean; value?: any; writable?: boolean; get?(): any; set?(v: any): void }
interface PropertyDescriptorMap { [key: string]: PropertyDescriptor }

interface Function {
  apply(thisArg: any, argArray?: any): any;
  call(thisArg: any, ...argArray: any[]): any;
  bind(thisArg: any, ...argArray: any[]): any;
  toString(): string;
  prototype: any;
  readonly length: number;
  readonly name: string;
  arguments: any;
  caller: Function;
}
/** What `f.bind(self, first)` gives. */
type $Bound<R> = (...args: any[]) => R;
interface FunctionConstructor { new (...args: string[]): Function; (...args: string[]): Function; readonly prototype: Function }
declare const Function: FunctionConstructor;

interface Boolean { valueOf(): boolean }
interface BooleanConstructor { new (value?: any): Boolean; <T>(value?: T): boolean; readonly prototype: Boolean }
declare const Boolean: BooleanConstructor;
interface Number {
  toString(radix?: number): string; toFixed(digits?: number): string; toExponential(digits?: number): string; toPrecision(digits?: number): string; valueOf(): number; toLocaleString(locales?: any, options?: any): string;
}
interface NumberConstructor {
  new (value?: any): Number; (value?: any): number; readonly prototype: Number; readonly MAX_VALUE: number; readonly MIN_VALUE: number; readonly NaN: number; readonly NEGATIVE_INFINITY: number; readonly POSITIVE_INFINITY: number;
  readonly EPSILON: number; readonly MAX_SAFE_INTEGER: number; readonly MIN_SAFE_INTEGER: number;
  isFinite(n: unknown): boolean; isInteger(n: unknown): boolean; isNaN(n: unknown): boolean; isSafeInteger(n: unknown): boolean; parseFloat(s: string): number; parseInt(s: string, radix?: number): number;
}
declare const Number: NumberConstructor;
interface BigInt { toString(radix?: number): string; valueOf(): bigint; toLocaleString(): string }
interface BigIntConstructor { (value: any): bigint; readonly prototype: BigInt; asIntN(bits: number, int: bigint): bigint; asUintN(bits: number, int: bigint): bigint }
declare const BigInt: BigIntConstructor;
interface Symbol { toString(): string; valueOf(): symbol; readonly description: string | undefined }
interface SymbolConstructor {
  (description?: string | number): symbol; readonly prototype: Symbol; for(key: string): symbol; keyFor(sym: symbol): string | undefined; readonly iterator: symbol; readonly asyncIterator: symbol; readonly hasInstance: symbol;
  readonly toPrimitive: symbol; readonly toStringTag: symbol; readonly species: symbol; readonly dispose: symbol; readonly asyncDispose: symbol;
}
declare const Symbol: SymbolConstructor;

interface String extends Iterable<string> {
  toString(): string; charAt(pos: number): string; charCodeAt(index: number): number; codePointAt(pos: number): number | undefined; at(index: number): string | undefined; concat(...strings: string[]): string;
  indexOf(s: string, position?: number): number; lastIndexOf(s: string, position?: number): number; includes(s: string, position?: number): boolean; startsWith(s: string, position?: number): boolean; endsWith(s: string, position?: number): boolean;
  localeCompare(that: string, locales?: any, options?: any): number; normalize(form?: string): string; padStart(n: number, fill?: string): string; padEnd(n: number, fill?: string): string; repeat(count: number): string;
  match(matcher: any): RegExpMatchArray | null; matchAll(regexp: RegExp): IterableIterator<RegExpExecArray>;
  replace(searchValue: any, replaceValue: string): string; replace(searchValue: any, replacer: (substring: string, ...args: any[]) => string): string;
  replaceAll(searchValue: any, replaceValue: string): string; replaceAll(searchValue: any, replacer: (substring: string, ...args: any[]) => string): string;
  search(searcher: any): number; slice(start?: number, end?: number): string; split(separator: any, limit?: number): string[]; substring(start: number, end?: number): string; substr(from: number, length?: number): string;
  toLowerCase(): string; toUpperCase(): string; toLocaleLowerCase(locales?: any): string; toLocaleUpperCase(locales?: any): string; trim(): string; trimStart(): string; trimEnd(): string; trimLeft(): string; trimRight(): string;
  readonly length: number; valueOf(): string; isWellFormed(): boolean; toWellFormed(): string; anchor(name: string): string; link(url: string): string;
  readonly [index: number]: string;
  [Symbol.iterator](): IterableIterator<string>;
}
interface StringConstructor { new (value?: any): String; (value?: any): string; readonly prototype: String; fromCharCode(...codes: number[]): string; fromCodePoint(...codes: number[]): string; raw(template: any, ...substitutions: any[]): string }
declare const String: StringConstructor;
interface TemplateStringsArray extends ReadonlyArray<string> { readonly raw: readonly string[] }

interface RegExp { exec(string: string): RegExpExecArray | null; test(string: string): boolean; readonly source: string; readonly flags: string; readonly global: boolean; readonly ignoreCase: boolean; readonly multiline: boolean; lastIndex: number; compile(): this; toString(): string }
interface RegExpMatchArray extends Array<string> { index?: number; input?: string; 0: string; groups?: { [key: string]: string } }
interface RegExpExecArray extends Array<string> { index: number; input: string; 0: string; groups?: { [key: string]: string } }
interface RegExpConstructor { new (pattern: RegExp | string, flags?: string): RegExp; (pattern: RegExp | string, flags?: string): RegExp; readonly prototype: RegExp }
declare const RegExp: RegExpConstructor;

interface IteratorYieldResult<T> { done?: false; value: T }
interface IteratorReturnResult<R> { done: true; value: R }
type IteratorResult<T, R = any> = IteratorYieldResult<T> | IteratorReturnResult<R>;
interface Iterator<T, R = any, N = any> { next(...value: any[]): IteratorResult<T, R>; return?(value?: R): IteratorResult<T, R>; throw?(e?: any): IteratorResult<T, R> }
interface Iterable<T, R = any, N = any> { [Symbol.iterator](): Iterator<T, R, N> }
interface IteratorObject<T, R = unknown, N = unknown> extends Iterator<T, R, N>, Iterable<T, R, N> {
  map<U>(callback: (value: T, index: number) => U): IteratorObject<U>;
  filter<S extends T>(predicate: (value: T, index: number) => value is S): IteratorObject<S>;
  filter(predicate: (value: T, index: number) => unknown): IteratorObject<T>;
  take(limit: number): IteratorObject<T>;
  drop(count: number): IteratorObject<T>;
  flatMap<U>(callback: (value: T, index: number) => Iterator<U> | Iterable<U>): IteratorObject<U>;
  reduce<U>(callback: (previous: U, current: T, index: number) => U, initial: U): U;
  reduce(callback: (previous: T, current: T, index: number) => T, initial?: T): T;
  toArray(): T[];
  forEach(callback: (value: T, index: number) => void): void;
  some(predicate: (value: T, index: number) => unknown): boolean;
  every(predicate: (value: T, index: number) => unknown): boolean;
  find<S extends T>(predicate: (value: T, index: number) => value is S): S | undefined;
  find(predicate: (value: T, index: number) => unknown): T | undefined;
}
interface IterableIterator<T, R = any, N = any> extends IteratorObject<T, R, N> {}
interface ArrayIterator<T> extends IteratorObject<T> {}
interface MapIterator<T> extends IteratorObject<T> {}
interface SetIterator<T> extends IteratorObject<T> {}
interface Generator<T = unknown, R = any, N = any> extends IteratorObject<T, R, N> { next(...value: any[]): IteratorResult<T, R>; return(value: R): IteratorResult<T, R>; throw(e: any): IteratorResult<T, R> }
interface AsyncIterator<T, R = any, N = any> { next(...value: any[]): Promise<IteratorResult<T, R>>; return?(value?: any): Promise<IteratorResult<T, R>>; throw?(e?: any): Promise<IteratorResult<T, R>> }
interface AsyncIterable<T, R = any, N = any> { [Symbol.asyncIterator](): AsyncIterator<T, R, N> }
interface AsyncIterableIterator<T, R = any, N = any> extends AsyncIterator<T, R, N>, AsyncIterable<T, R, N> {}
interface AsyncGenerator<T = unknown, R = any, N = any> extends AsyncIterator<T, R, N>, AsyncIterable<T, R, N> { return(value: any): Promise<IteratorResult<T, R>>; throw(e: any): Promise<IteratorResult<T, R>> }

interface ArrayLike<T> { readonly length: number; readonly [n: number]: T }
interface ConcatArray<T> extends ArrayLike<T> { join(separator?: string): string; slice(start?: number, end?: number): T[] }
interface ReadonlyArray<T> extends Iterable<T>, ConcatArray<T> {
  readonly length: number;
  toString(): string;
  toLocaleString(): string;
  concat(...items: (T | ConcatArray<T>)[]): T[];
  join(separator?: string): string;
  slice(start?: number, end?: number): T[];
  indexOf(item: T, from?: number): number;
  lastIndexOf(item: T, from?: number): number;
  includes(item: T, from?: number): boolean;
  every<S extends T>(predicate: (value: T, index: number, array: readonly T[]) => value is S, thisArg?: any): this is readonly S[];
  every(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): boolean;
  some(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): boolean;
  forEach(callback: (value: T, index: number, array: readonly T[]) => void, thisArg?: any): void;
  map<U>(callback: (value: T, index: number, array: readonly T[]) => U, thisArg?: any): U[];
  filter<S extends T>(predicate: (value: T, index: number, array: readonly T[]) => value is S, thisArg?: any): S[];
  filter(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): T[];
  reduce(callback: (previous: T, current: T, index: number, array: readonly T[]) => T): T;
  reduce(callback: (previous: T, current: T, index: number, array: readonly T[]) => T, initial: T): T;
  reduce<U>(callback: (previous: U, current: T, index: number, array: readonly T[]) => U, initial: U): U;
  reduceRight(callback: (previous: T, current: T, index: number, array: readonly T[]) => T): T;
  reduceRight(callback: (previous: T, current: T, index: number, array: readonly T[]) => T, initial: T): T;
  reduceRight<U>(callback: (previous: U, current: T, index: number, array: readonly T[]) => U, initial: U): U;
  find<S extends T>(predicate: (value: T, index: number, array: readonly T[]) => value is S, thisArg?: any): S | undefined;
  find(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): T | undefined;
  findIndex(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): number;
  findLast<S extends T>(predicate: (value: T, index: number, array: readonly T[]) => value is S, thisArg?: any): S | undefined;
  findLast(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): T | undefined;
  findLastIndex(predicate: (value: T, index: number, array: readonly T[]) => unknown, thisArg?: any): number;
  flatMap<U>(callback: (value: T, index: number, array: T[]) => U | readonly U[], thisArg?: any): U[];
  flat<A, D extends number = 1>(depth?: D): FlatArray<A, D>[];
  entries(): ArrayIterator<[number, T]>;
  keys(): ArrayIterator<number>;
  values(): ArrayIterator<T>;
  at(index: number): T | undefined;
  toReversed(): T[];
  toSorted(compare?: (a: T, b: T) => number): T[];
  toSpliced(start: number, deleteCount: number, ...items: T[]): T[];
  with(index: number, value: T): T[];
  readonly [n: number]: T;
  [Symbol.iterator](): ArrayIterator<T>;
}
interface Array<T> extends ReadonlyArray<T> {
  length: number;
  push(...items: T[]): number;
  pop(): T | undefined;
  shift(): T | undefined;
  unshift(...items: T[]): number;
  splice(start: number, deleteCount?: number, ...items: T[]): T[];
  sort(compare?: (a: T, b: T) => number): this;
  reverse(): T[];
  fill(value: T, start?: number, end?: number): this;
  copyWithin(target: number, start: number, end?: number): this;
  every<S extends T>(predicate: (value: T, index: number, array: T[]) => value is S, thisArg?: any): this is S[];
  every(predicate: (value: T, index: number, array: T[]) => unknown, thisArg?: any): boolean;
  [n: number]: T;
}
interface ArrayConstructor {
  new (length?: number): any[];
  new <T>(...items: T[]): T[];
  (length?: number): any[];
  <T>(...items: T[]): T[];
  isArray(arg: any): arg is any[];
  from<T>(source: Iterable<T> | ArrayLike<T>): T[];
  from<T, U>(source: Iterable<T> | ArrayLike<T>, map: (value: T, index: number) => U, thisArg?: any): U[];
  fromAsync<T>(source: AsyncIterable<T> | Iterable<T | PromiseLike<T>> | ArrayLike<T | PromiseLike<T>>): Promise<T[]>;
  of<T>(...items: T[]): T[];
  readonly prototype: any[];
}
declare const Array: ArrayConstructor;

interface ReadonlyMap<K, V> extends Iterable<[K, V]> {
  forEach(callback: (value: V, key: K, map: ReadonlyMap<K, V>) => void, thisArg?: any): void;
  get(key: K): V | undefined;
  has(key: K): boolean;
  readonly size: number;
  entries(): MapIterator<[K, V]>;
  keys(): MapIterator<K>;
  values(): MapIterator<V>;
  [Symbol.iterator](): MapIterator<[K, V]>;
}
interface Map<K, V> extends ReadonlyMap<K, V> {
  clear(): void;
  delete(key: K): boolean;
  forEach(callback: (value: V, key: K, map: Map<K, V>) => void, thisArg?: any): void;
  set(key: K, value: V): this;
}
interface MapConstructor {
  new (): Map<any, any>;
  new <K, V>(entries?: readonly (readonly [K, V])[] | null): Map<K, V>;
  new <K, V>(iterable?: Iterable<readonly [K, V]> | null): Map<K, V>;
  groupBy<K, T>(items: Iterable<T>, keySelector: (item: T, index: number) => K): Map<K, T[]>;
  readonly prototype: Map<any, any>;
}
declare const Map: MapConstructor;
interface WeakMap<K, V> { delete(key: K): boolean; get(key: K): V | undefined; has(key: K): boolean; set(key: K, value: V): this }
interface WeakMapConstructor { new <K = any, V = any>(entries?: Iterable<readonly [K, V]> | null): WeakMap<K, V>; readonly prototype: WeakMap<any, any> }
declare const WeakMap: WeakMapConstructor;
interface ReadonlySet<T> extends Iterable<T> {
  forEach(callback: (value: T, value2: T, set: ReadonlySet<T>) => void, thisArg?: any): void;
  has(value: T): boolean;
  readonly size: number;
  entries(): SetIterator<[T, T]>;
  keys(): SetIterator<T>;
  values(): SetIterator<T>;
  union<U>(other: ReadonlySet<U>): Set<T | U>;
  intersection<U>(other: ReadonlySet<U>): Set<T & U>;
  difference<U>(other: ReadonlySet<U>): Set<T>;
  symmetricDifference<U>(other: ReadonlySet<U>): Set<T | U>;
  isSubsetOf(other: ReadonlySet<unknown>): boolean;
  isSupersetOf(other: ReadonlySet<unknown>): boolean;
  isDisjointFrom(other: ReadonlySet<unknown>): boolean;
  [Symbol.iterator](): SetIterator<T>;
}
interface Set<T> extends ReadonlySet<T> {
  add(value: T): this;
  clear(): void;
  delete(value: T): boolean;
  forEach(callback: (value: T, value2: T, set: Set<T>) => void, thisArg?: any): void;
}
interface SetConstructor { new <T = any>(values?: readonly T[] | null): Set<T>; new <T>(iterable?: Iterable<T> | null): Set<T>; readonly prototype: Set<any> }
declare const Set: SetConstructor;
interface WeakSet<T> { add(value: T): this; delete(value: T): boolean; has(value: T): boolean }
interface WeakSetConstructor { new <T = any>(values?: Iterable<T> | null): WeakSet<T>; readonly prototype: WeakSet<any> }
declare const WeakSet: WeakSetConstructor;
interface WeakRef<T> { deref(): T | undefined }
interface WeakRefConstructor { new <T>(target: T): WeakRef<T>; readonly prototype: WeakRef<any> }
declare const WeakRef: WeakRefConstructor;
interface FinalizationRegistry<T> { register(target: any, heldValue: T, unregisterToken?: any): void; unregister(token: any): boolean }
interface FinalizationRegistryConstructor { new <T>(cleanup: (heldValue: T) => void): FinalizationRegistry<T> }
declare const FinalizationRegistry: FinalizationRegistryConstructor;

interface PromiseLike<T> {
  then<R1 = T, R2 = never>(onfulfilled?: ((value: T) => R1 | PromiseLike<R1>) | null | undefined, onrejected?: ((reason: any) => R2 | PromiseLike<R2>) | null | undefined): PromiseLike<R1 | R2>;
}
interface Promise<T> extends PromiseLike<T> {
  then<R1 = T, R2 = never>(onfulfilled?: ((value: T) => R1 | PromiseLike<R1>) | null | undefined, onrejected?: ((reason: any) => R2 | PromiseLike<R2>) | null | undefined): Promise<R1 | R2>;
  catch<R = never>(onrejected?: ((reason: any) => R | PromiseLike<R>) | null | undefined): Promise<T | R>;
  finally(onfinally?: (() => void) | null | undefined): Promise<T>;
}
interface PromiseWithResolvers<T> { promise: Promise<T>; resolve: (value: T | PromiseLike<T>) => void; reject: (reason?: any) => void }
interface PromiseFulfilledResult<T> { status: "fulfilled"; value: T }
interface PromiseRejectedResult { status: "rejected"; reason: any }
type PromiseSettledResult<T> = PromiseFulfilledResult<T> | PromiseRejectedResult;
interface PromiseConstructor {
  readonly prototype: Promise<any>;
  new <T>(executor: (resolve: (value: T | PromiseLike<T>) => void, reject: (reason?: any) => void) => void): Promise<T>;
  all<T extends readonly unknown[] | []>(values: T): Promise<{ -readonly [P in keyof T]: Awaited<T[P]> }>;
  all<T>(values: Iterable<T | PromiseLike<T>>): Promise<Awaited<T>[]>;
  allSettled<T extends readonly unknown[] | []>(values: T): Promise<{ -readonly [P in keyof T]: PromiseSettledResult<Awaited<T[P]>> }>;
  allSettled<T>(values: Iterable<T | PromiseLike<T>>): Promise<PromiseSettledResult<Awaited<T>>[]>;
  race<T extends readonly unknown[] | []>(values: T): Promise<Awaited<T[number]>>;
  race<T>(values: Iterable<T | PromiseLike<T>>): Promise<Awaited<T>>;
  any<T extends readonly unknown[] | []>(values: T): Promise<Awaited<T[number]>>;
  any<T>(values: Iterable<T | PromiseLike<T>>): Promise<Awaited<T>>;
  reject<T = never>(reason?: any): Promise<T>;
  resolve(): Promise<void>;
  resolve<T>(value: T): Promise<Awaited<T>>;
  withResolvers<T>(): PromiseWithResolvers<T>;
  try<T>(callback: (...args: any[]) => T | PromiseLike<T>, ...args: any[]): Promise<Awaited<T>>;
}
declare const Promise: PromiseConstructor;

interface Error { name: string; message: string; stack?: string; cause?: unknown }
interface ErrorConstructor { new (message?: string, options?: any): Error; (message?: string, options?: any): Error; readonly prototype: Error; captureStackTrace(target: object, constructor?: Function): void; stackTraceLimit: number }
declare const Error: ErrorConstructor;
interface EvalError extends Error {}
interface RangeError extends Error {}
interface ReferenceError extends Error {}
interface SyntaxError extends Error {}
interface TypeError extends Error {}
interface URIError extends Error {}
interface AggregateError extends Error { errors: any[] }
declare const EvalError: { new (message?: string, options?: any): EvalError; (message?: string): EvalError; readonly prototype: EvalError };
declare const RangeError: { new (message?: string, options?: any): RangeError; (message?: string): RangeError; readonly prototype: RangeError };
declare const ReferenceError: { new (message?: string, options?: any): ReferenceError; (message?: string): ReferenceError; readonly prototype: ReferenceError };
declare const SyntaxError: { new (message?: string, options?: any): SyntaxError; (message?: string): SyntaxError; readonly prototype: SyntaxError };
declare const TypeError: { new (message?: string, options?: any): TypeError; (message?: string): TypeError; readonly prototype: TypeError };
declare const URIError: { new (message?: string, options?: any): URIError; (message?: string): URIError; readonly prototype: URIError };
declare const AggregateError: { new (errors: Iterable<any>, message?: string): AggregateError; readonly prototype: AggregateError };

interface Date {
  toString(): string; toDateString(): string; toTimeString(): string; toLocaleString(locales?: any, options?: any): string; toLocaleDateString(locales?: any, options?: any): string; toLocaleTimeString(locales?: any, options?: any): string; valueOf(): number;
  getTime(): number; getFullYear(): number; getUTCFullYear(): number; getMonth(): number; getUTCMonth(): number; getDate(): number; getUTCDate(): number; getDay(): number; getUTCDay(): number; getHours(): number; getUTCHours(): number;
  getMinutes(): number; getUTCMinutes(): number; getSeconds(): number; getUTCSeconds(): number; getMilliseconds(): number; getUTCMilliseconds(): number; getTimezoneOffset(): number; setTime(time: number): number; setMilliseconds(ms: number): number;
  setUTCMilliseconds(ms: number): number; setSeconds(sec: number, ms?: number): number; setUTCSeconds(sec: number, ms?: number): number; setMinutes(min: number, sec?: number, ms?: number): number; setUTCMinutes(min: number, sec?: number, ms?: number): number;
  setHours(hours: number, min?: number, sec?: number, ms?: number): number; setUTCHours(hours: number, min?: number, sec?: number, ms?: number): number; setDate(date: number): number; setUTCDate(date: number): number;
  setMonth(month: number, date?: number): number; setUTCMonth(month: number, date?: number): number; setFullYear(year: number, month?: number, date?: number): number; setUTCFullYear(year: number, month?: number, date?: number): number;
  toUTCString(): string; toISOString(): string; toJSON(key?: any): string;
}
interface DateConstructor { new (...args: any[]): Date; (): string; readonly prototype: Date; parse(s: string): number; UTC(year: number, month?: number, date?: number, hours?: number, minutes?: number, seconds?: number, ms?: number): number; now(): number }
declare const Date: DateConstructor;

interface JSON { parse(text: string, reviver?: (this: any, key: string, value: any) => any): any; stringify(value: any, replacer?: any, space?: string | number): string }
declare const JSON: JSON;
interface Math {
  readonly E: number; readonly LN10: number; readonly LN2: number; readonly LOG2E: number; readonly LOG10E: number; readonly PI: number; readonly SQRT1_2: number; readonly SQRT2: number;
  abs(x: number): number; acos(x: number): number; asin(x: number): number; atan(x: number): number; atan2(y: number, x: number): number; ceil(x: number): number; cos(x: number): number; exp(x: number): number; floor(x: number): number; log(x: number): number;
  max(...values: number[]): number; min(...values: number[]): number; pow(x: number, y: number): number; random(): number; round(x: number): number; sin(x: number): number; sqrt(x: number): number; tan(x: number): number; clz32(x: number): number; imul(x: number, y: number): number;
  sign(x: number): number; log10(x: number): number; log2(x: number): number; log1p(x: number): number; expm1(x: number): number; cosh(x: number): number; sinh(x: number): number; tanh(x: number): number; acosh(x: number): number; asinh(x: number): number; atanh(x: number): number;
  hypot(...values: number[]): number; trunc(x: number): number; fround(x: number): number; cbrt(x: number): number;
}
declare const Math: Math;
declare const Reflect: {
  apply(target: Function, thisArgument: any, argumentsList: any): any; construct(target: Function, argumentsList: any, newTarget?: Function): any; defineProperty(target: object, key: PropertyKey, attributes: any): boolean; deleteProperty(target: object, key: PropertyKey): boolean;
  get(target: object, key: PropertyKey, receiver?: any): any; getOwnPropertyDescriptor(target: object, key: PropertyKey): PropertyDescriptor | undefined; getPrototypeOf(target: object): object | null; has(target: object, key: PropertyKey): boolean;
  isExtensible(target: object): boolean; ownKeys(target: object): (string | symbol)[]; preventExtensions(target: object): boolean; set(target: object, key: PropertyKey, value: any, receiver?: any): boolean; setPrototypeOf(target: object, proto: object | null): boolean;
};
interface ProxyHandler<T> {
  apply?(target: T, thisArg: any, argArray: any[]): any; construct?(target: T, argArray: any[], newTarget: Function): object; defineProperty?(target: T, p: string | symbol, attributes: PropertyDescriptor): boolean; deleteProperty?(target: T, p: string | symbol): boolean;
  get?(target: T, p: string | symbol, receiver: any): any; getOwnPropertyDescriptor?(target: T, p: string | symbol): PropertyDescriptor | undefined; getPrototypeOf?(target: T): object | null; has?(target: T, p: string | symbol): boolean; isExtensible?(target: T): boolean;
  ownKeys?(target: T): ArrayLike<string | symbol>; preventExtensions?(target: T): boolean; set?(target: T, p: string | symbol, newValue: any, receiver: any): boolean; setPrototypeOf?(target: T, v: object | null): boolean;
}
interface ProxyConstructor { new <T extends object>(target: T, handler: ProxyHandler<T>): T; revocable<T extends object>(target: T, handler: ProxyHandler<T>): { proxy: T; revoke: () => void } }
declare const Proxy: ProxyConstructor;

interface ArrayBuffer { readonly byteLength: number; slice(begin?: number, end?: number): ArrayBuffer }
interface ArrayBufferConstructor { new (byteLength: number): ArrayBuffer; isView(arg: any): boolean; readonly prototype: ArrayBuffer }
declare const ArrayBuffer: ArrayBufferConstructor;
interface SharedArrayBuffer { readonly byteLength: number; slice(begin?: number, end?: number): SharedArrayBuffer }
declare const SharedArrayBuffer: { new (byteLength: number): SharedArrayBuffer; readonly prototype: SharedArrayBuffer };
interface DataView { readonly buffer: ArrayBuffer; readonly byteLength: number; readonly byteOffset: number }
declare const DataView: { new (buffer: any, byteOffset?: number, byteLength?: number): DataView; readonly prototype: DataView };
declare class TypedNumbers extends ReadonlyArray<number> {
  constructor(...args: any[]);
  static from(source: any, map?: (value: any, index: number) => any, thisArg?: any): any;
  static of(...items: any[]): any;
  static readonly BYTES_PER_ELEMENT: number;
  readonly buffer: ArrayBuffer; readonly byteLength: number; readonly byteOffset: number;
  set(array: ArrayLike<number>, offset?: number): void;
  subarray(begin?: number, end?: number): this;
  slice(start?: number, end?: number): this;
  fill(value: number, start?: number, end?: number): this;
  sort(compare?: (a: number, b: number) => number): this;
  reverse(): this;
}
declare class Int8Array extends TypedNumbers {}
declare class Uint8Array extends TypedNumbers {}
declare class Uint8ClampedArray extends TypedNumbers {}
declare class Int16Array extends TypedNumbers {}
declare class Uint16Array extends TypedNumbers {}
declare class Int32Array extends TypedNumbers {}
declare class Uint32Array extends TypedNumbers {}
declare class Float32Array extends TypedNumbers {}
declare class Float64Array extends TypedNumbers {}

declare function parseInt(s: string, radix?: number): number;
declare function parseFloat(s: string): number;
declare function isNaN(n: number): boolean;
declare function isFinite(n: number): boolean;
declare function encodeURIComponent(s: any): string;
declare function decodeURIComponent(s: string): string;
declare function encodeURI(s: string): string;
declare function decodeURI(s: string): string;
declare function structuredClone<T>(value: T, options?: any): T;
