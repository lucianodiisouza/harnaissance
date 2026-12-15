export interface Todo {
  id: number;
  text: string;
  done: boolean;
}

export type Action =
  | { type: "add"; text: string }
  | { type: "toggle"; id: number }
  | { type: "remove"; id: number };

export function reduce(state: Todo[], action: Action): Todo[] {
  switch (action.type) {
    case "add": {
      const id = state.length + 1;
      return [...state, { id, text: action.text, done: false }];
    }
    case "toggle":
      return state.map((t) => (t.id === action.id ? { ...t, done: true } : t));
    case "remove":
      return state.filter((t) => t.id === action.id);
  }
}
