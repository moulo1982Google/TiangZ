import {
  entityExtensionHandler,
  hotfixFor,
  rpcHandler,
} from "../../app/model/public";

@hotfixFor(null as never)
class PrivateHotfixSystem {
  #state = 0;
  static #staticHelper(): void {}
  #helper(): void {}
  get #computed(): number { return 1; }
  set #computed(_value: number) {}
  normalMethod(): void {
    void this.#state;
    PrivateHotfixSystem.#staticHelper();
    this.#helper();
    void this.#computed;
    this.#computed = 2;
  }
}

@rpcHandler(null as never, null as never)
class PrivateRpcHandler {
  #helper(): void {}
  handle(): void {
    this.#helper();
  }
}

@entityExtensionHandler(null as never, { id: "org.tiangz.fixture.private-extension" })
class PrivateExtensionHandler {
  get #tag(): string { return "x"; }
  Attach(): void {
    void this.#tag;
  }
}

class PlainPrivateClass {
  #helper(): void {}
  get #tag(): number { return 1; }
  use(): void {
    this.#helper();
    void this.#tag;
  }
}

function hotfixForLocal() { return (_target: Function): void => {}; }
@hotfixForLocal()
class UnrelatedPrivateClass {
  #helper(): void {}
  use(): void {
    this.#helper();
  }
}

void PrivateHotfixSystem;
void PrivateRpcHandler;
void PrivateExtensionHandler;
void PlainPrivateClass;
void UnrelatedPrivateClass;
